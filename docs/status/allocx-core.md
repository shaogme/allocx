# allocx-core：请求、能力和归属

生产包，`no_std`，可直接路径依赖，无常规依赖，`default=[]`。未禁发布；
[归档记录](#归档与验证范围)只证明对应提交能否在本机打包验证，不表示已发布。
本页按 [Core](../spec/core.md)、[域](../spec/domain.md) 与
[包内 C1 至 C11](../../crates/allocx-core/src/invariants.md#C1) 区分语义和实现。

表中省略 `allocx_core::`；基础表示无额外特性或目标门，`D` 表示 `diagnostics` 模块。
门面总是以 `allocx::core` 重导出原包；`ViaClone` 还在门面根可见。
`allocx/inspect-ext` 会启用本包同名特性，`allocx/diagnostic-events` 只弱转发给选中的叶包，
不能单据门面名称推断本包的事件特性。安全列 `n/a` 不是 unsafe 豁免；
调用方和实现方分别受方法与 trait 的 `# Safety` 和所列条款约束。

## 字节请求与错误

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| GRANT01 | `AllocGoal / InvalidCeiling / LiveBlock / OwnedBlock` | 基础 | [AX-1005](../decisions/AX-1005-live-grants.md) 候选：唯一 owner 保存原始指针、精确请求 R 和可访问 g；只经实际签发者归还。普通精确块与允许余量块走同一协议。 | present | exported | experimental | GRANT,GRANT-MIRI | CORE-REQUEST,CORE-OWNERSHIP | SAFE-CORE |
| GRANT02 | `LiveBlock::{try_into_exact,rebind_exact} / ExactStorage / ExactBase` | 基础 | [AX-1005](../decisions/AX-1005-live-grants.md) 候选：仅等长时可压缩为精确票，分离见证或改绑布局后须按可逆映射恢复唯一记录。 | present | exported | experimental | GRANT,GRANT-MIRI | CORE-RESIZE | SAFE-CORE |
| GRANT04 | `typed::OwnedValue::{try_new_in,allocator,get,get_mut,into_inner,try_clone_in}` | 基础 | 单值精确票由类型证明布局；先备槽再克隆，字段在析构展开时归还块。 | present | exported | experimental | OWNED-VALUE,OWNED-VALUE-MIRI | CORE-OWNERSHIP | SAFE-CORE |
| GRANT03 | `typed::{Prefix,Tail,Remainder,ReservePolicy,Growth,GrantPolicy} / ExactOnly` | 基础 | [AX-1005](../decisions/AX-1005-live-grants.md) 候选：一个 RawBuffer 持槽，前缀及游标不分模式；ExactOnly 在发放时限幅，归还不改票。 | present | exported | experimental | PREFIX,PREFIX-MIRI | CORE-OWNERSHIP | SAFE-CORE |
| SLOT01 | `LiveSlot / SlotPublication / Allocate::try_allocate_into / Release::release_from` | 基础 | [AX-1005](../decisions/AX-1005-live-grants.md) 候选：预写精确请求与授权长度，成功后仅发布指针；归还清空同一槽。值式适配保留同一个原域和当前承诺。 | present | exported | experimental | SLOT,SLOT-MIRI | CORE-REQUEST,CORE-OWNERSHIP | SAFE-CORE |
| K01 | `AllocRequest::{try_new,layout}`、`AllocRequestError` | 基础 | 有效 Layout 再拒绝零大小为 ZeroSize；保留精确布局 | present | exported | unspecified | K-BASE,K-TEST | CORE-REQUEST,C1 | SAFE-CORE |
| K02 | `AllocError`、`AllocErrorKind`、`ErrorCause`、`ErrorFlags` | 基础 | 具名构造，kind 为末因；with_prior 合并首末、类别位和饱和 u16 次数，超过两个原因即截断 | present | exported | unspecified | K-ERR,K-TEST | CORE-ERROR | SAFE-CORE |
| K03 | `BackendDomain`、`BackendError` | 基础 | 内置 UNKNOWN、POSIX_ERRNO、WINDOWS_LAST_ERROR、WASI_ERRNO；custom 仅接受 128 至 255，代码 i32。Display 可显示域和码 | present | exported | unspecified | K-ERR,K-TEST | CORE-ERROR | SAFE-CORE |
| K04 | `ReserveError`、`From<AllocError>` | 基础 | CapacityOverflow、GrantCeilingTooSmall 与 Alloc(原摘要) 分开，不携失败输入值 | present | exported | unspecified | PREFIX,PREFIX-MIRI | CORE-REQUEST,CORE-ERROR | SAFE-CORE |
| K05 | 旧 `AllocError::Exhausted` 等枚举变体 | 基础 | 已改为私有字段结构体。以 `AllocError::exhausted()` 构造，用非穷尽 AllocErrorKind 匹配类别 | removed | not-exported | n/a | K-ERR | CORE-ERROR | n/a |

`Display` 的实际输出可见 [ErrorCause](../../crates/allocx-core/src/contracts/error.rs#L185-L199)
和 [AllocError](../../crates/allocx-core/src/contracts/error.rs#L307-L321)。
不要将任意后端传入的错误码视为已脱敏数据；是否进一步限制输出不由此表决定。

## 申请、归还、改容和维护

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| K06 | `Allocate::try_allocate` | 基础 | unsafe trait，安全调用；接受 AllocGoal，返回 LiveBlock 或错误。exact 是默认，ceiling 只允许余量而不保证。共享和可变引用均转发 | present | exported | unspecified | K-BASE,K-TEST | CORE-CAPABILITY,C2,C3,C4 | SAFE-CORE |
| K07 | `Allocate::try_allocate_zeroed` | `A: Allocate + ?Sized` | 端点可覆盖；成功实际 g 全零，默认签发一次再清零，失败原样转交；零比特未必是合法 T | present | exported | unspecified | K-ZERO26,K-BRIDGE26,K-PIPE26 | CORE-CAPABILITY,C7 | SAFE-CORE |
| K08 | `Release::release` | 基础，Release: Allocate | unsafe trait 和方法；原端点消费当前唯一记录，仍按精确请求归还；不分配、不展开、无 Result | present | exported | unspecified | K-REL,K-TEST | CORE-CAPABILITY,C5,C6 | SAFE-CORE |
| K09 | `Release::try_resize`、`ResizeRange` | 基础，Release | unsafe 操作；通过唯一可变借用换代，返回 Result<(),AllocError>；完整同时映射，源按旧 g，目标按新 r；Err 保留原记录、内容和 owner。`&A`、`&mut A` 转发覆盖实现 | present | exported | unspecified | K-REL,K-OWNTEST,K-DOMTEST | CORE-RESIZE,C8 | SAFE-CORE |
| K10 | `replace_via_copy` | 基础，Release | unsafe；仅端点实现者使用，先验范围，通过本层申请、复制、归还，不递归调 try_resize；申请失败原样返回 | present | exported | unspecified | K-REL,K-OWNTEST | CORE-RESIZE,C5,C8 | SAFE-CORE |
| K11 | `validate_resize_ranges` | 基础 | 安全算术检查，空段也验端点，源和目标分别判重叠；O(r²)、无分配，失败 CorruptState。不能证明值、对齐或所有权 | present | exported | unspecified | K-RANGE,K-TEST | CORE-RESIZE,C7,C8 | SAFE-CORE |
| K12 | `InPlaceResize::try_resize_in_place` | `A: InPlaceResize` 及其两种引用 | unsafe；同址同来源保留前缀，增长尾部未初始化，Err 旧块不变 | present | exported | unspecified | K-OPT,K-TEST,K-DOMTEST | CORE-RESIZE,C8,C11 | SAFE-CORE |
| K13 | `Trim::try_trim`、`TrimReport`、`TrimError` | `A: Trim` 或 `&mut A` | unsafe trait，安全独占调用；零目标无操作，按实际归还的字节和块数报告，Err 带 completed 与 cause | present | exported | unspecified | K-OPT,K-TEST | CORE-TRIM,C9 | SAFE-CORE |
| K14 | `Trim for &A`、`Trim for DomainRef / TaggedDomainRef` | 共享借用 | 无通用转发；共享不授予独占维护权 | absent | not-exported | n/a | K-OPT,K-DOMAIN | CORE-TRIM | n/a |
| K15 | `Reset` | 基础 | 无通用重置 trait；具体区域须自行证明生命周期边界 | absent | not-exported | n/a | K-ROOT | CORE-CAPABILITY | n/a |

### 零签发迁移

移除 `Zeroed` trait 和 blanket 实现；原导入、泛型约束改为 `Allocate`。
原 `a.try_allocate_zeroed(request)` 改为 `a.try_allocate_zeroed(request.exact())`；
原 `a.try_allocate_zeroed_goal(goal)` 改为 `a.try_allocate_zeroed(goal)`。
普通申请、直接槽签发和改容协议不变，无须给端点添加 `Release`。

- 共享/可变引用、同域句柄保留内层覆盖；`ExactOnly` 转发前将上限收为原请求。
- [标准桥](allocx-interop.md) 显式导入时调用所选实例的原生零签发；导出时先占槽、再调用完整端点。
- Quota（含 sharded/lane）、Overlap、Stats（含 atomic/lane）、testkit 使用默认实现，保持计量、拒绝和注错。
  路由、尺寸类、分片、锁、缓存与 Arena/Buddy/Slab 同样先走外层普通事务一次，再清实际授权。
  命中缓存、重用空闲槽或取得新 extent 本身均不是零字节证明。这些层不声称透传内层零签发快路。

## 存储和值

[AX-1004](../decisions/AX-1004-typed-prefix.md) 为提案，以下记录该分支的实现差异。独立的借用槽不再通过 InitGuard 管理。

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| K16 | `BlockGuard::{try_new,pointer,request}`、Drop | `A: Release + ?Sized` | 借用 A，失败无新 owner；查阅不转交，armed 时析构归还一次 | present | exported | unspecified | K-RAW,K-OWNTEST | CORE-OWNERSHIP,C6 | SAFE-CORE |
| K17 | `BlockGuard::into_raw_parts` | 同 K16 | 消耗守卫，转交 (借用的端点, LiveBlock)；独占 OwnedBlock 同时转交其句柄本身 | present | exported | unspecified | K-RAW,K-OWNTEST | CORE-OWNERSHIP,C5 | SAFE-CORE |
| K18 | `RawBuffer::{new,capacity,as_ptr,as_mut_ptr,allocator}`、Drop | `A: Release` | 拥有 A 和存储，不析构 T；空容量无块，零大小元素逻辑容量 usize::MAX。裸指针不证明初始化 | present | exported | unspecified | K-RAW,K-OWNTEST | CORE-OWNERSHIP,C7 | SAFE-CORE |
| K19 | `RawBuffer::try_with_capacity` | `A: Release` | 失败只返 ReserveError，输入 A 被消耗 | present | exported | unspecified | K-RAW | CORE-OWNERSHIP | SAFE-CORE |
| K20 | `RawBuffer::try_with_capacity_recovering_allocator` | `A: Release` | 失败返 (ReserveError,A)，成功记录实际存在的块及精确请求 | present | exported | unspecified | K-RAW,K-OWNTEST | CORE-OWNERSHIP,C5 | SAFE-CORE |
| K21 | `RawBuffer::try_set_capacity` | `A: Release` | unsafe，完整前缀；转零容量须无活值，布局或分配错误不换块、容量和内容 | present | exported | unspecified | K-MOVE,K-OWNTEST | CORE-RESIZE,CORE-OWNERSHIP,C8 | SAFE-CORE |
| K22 | `RawBuffer::try_set_capacity_circular` | `A: Release` | unsafe，提供真实头部与全部活值；有实际搬移时按逻辑序映射至多两段。原 exact 方法同精确布局时不线性化；显式重排版带新 grant，头非零且有值则源按旧 g 重映射 | present | exported | unspecified | PREFIX,PREFIX-MIRI | CORE-RESIZE,CORE-OWNERSHIP,C8 | SAFE-CORE |
| K23 | `RawBuffer<T,A>: Send` | `T: Send, A: Release + Send` | 指针和端点一起移动，元素须可转送 | present | exported | unspecified | K-RAW | CORE-OWNERSHIP,C10 | SAFE-CORE |
| K24 | `RawBuffer<T,A>: Sync` | `T: Sync, A: Release + Sync` | 共享访问不授予写入裸存储的权限 | present | exported | unspecified | K-RAW | CORE-OWNERSHIP,C10 | SAFE-CORE |
| K25 | `InitGuard::new` | 基础 | 旧版接口，见 AX-1004 迁移说明 | removed | not-exported | n/a | K-INIT,K-PREFIX | CORE-OWNERSHIP | n/a |
| K26 | `InitGuard::{try_push,initialized}`、Drop | 基础 | 旧版接口，见 AX-1004 迁移说明 | removed | not-exported | n/a | K-INIT,K-PREFIX | CORE-OWNERSHIP | n/a |
| K27 | `InitGuard::disarm` | 基础 | 旧版接口，见 AX-1004 迁移说明 | removed | not-exported | n/a | K-INIT,K-PREFIX | CORE-OWNERSHIP | n/a |
| K-P1 | `typed::Prefix::{new,try_with_capacity_recovering_allocator,try_one_in}` | 基础 | 从空、精确预留或一个值开始；申请失败恢复句柄及未写值 | present | exported | experimental | PREFIX,PREFIX-MIRI | CORE-OWNERSHIP,C7 | SAFE-CORE |
| K-P2 | `len,is_empty,usable_capacity,allocator,as_slice,as_mut_slice` | 基础 | 只借已初始化前缀，不能从外部设长度 | present | exported | experimental | PREFIX,PREFIX-MIRI | CORE-OWNERSHIP,C7 | SAFE-CORE |
| K-P3 | `try_set_capacity` | 基础 | 容量不能小于长度；失败保留旧请求；成功只保留新请求 | present | exported | experimental | PREFIX,PREFIX-MIRI | CORE-OWNERSHIP,C7 | SAFE-CORE |
| K-P4 | `try_push_reserved,insert_reserved,insert_copy_reserved,exchange_reserved` | 基础 | 不扩容，拒绝时不改双方；交换值，不交换块 | present | exported | experimental | K-PREFIX,K-PT | CORE-OWNERSHIP,C7 | SAFE-CORE |
| K-P5 | `pop,remove,swap_remove,truncate,Drop` | 基础 | 移出不留第二份所有权；本体逆序清理，先退休再析构 | present | exported | experimental | K-PREFIX,K-PT | CORE-OWNERSHIP,C7 | SAFE-CORE |
| K-P6 | `take_tail,typed::Tail` | 基础 | 独占借块；交接前先缩短父前缀；遗忘后父仍可复用 | present | exported | experimental | K-PREFIX,K-PT | CORE-OWNERSHIP,C7 | SAFE-CORE |
| K-P7 | `into_remainder,typed::Remainder` | 基础 | 消费整个 owner，包括精确请求和端点；与 Tail 一样双端可取，未取部分正序清理 | present | exported | experimental | K-PREFIX,K-PT | CORE-OWNERSHIP,C7 | SAFE-CORE |

## 域证明

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| K28 | `Domain::{new,handle}`、`DomainRef::tagged`、`TaggedDomainRef` | `A: Release` | 先组合再锚定，借出 Copy 和 Clone 句柄，不需端点或标签可复制；纯类型标签不存值、不改域，根不授予替换端点的可变访问 | present | exported | unspecified | K-TAG26,K-TRANSFER26,K-PIPE26 | DOMAIN-ENDPOINT,C5 | SAFE-CORE |
| K29 | `DomainRef / TaggedDomainRef: Allocate + Release` | `A: Release` | 通过同一端点转发整次请求，包括零签发、direct-slot 两端和完整 try_resize 覆盖及失败结果 | present | exported | unspecified | K-TAG26,K-TRANSFER26,K-PIPE26 | DOMAIN-ENDPOINT,CORE-RESIZE | SAFE-CORE |
| K30 | `DomainRef / TaggedDomainRef: InPlaceResize` | `A: InPlaceResize` | 按内层条件原地尝试，不保证一定成功 | present | exported | unspecified | K-TAG26,K-TRANSFER26,K-PIPE26 | DOMAIN-ENDPOINT,C8 | SAFE-CORE |
| K31 | `DomainRef / TaggedDomainRef: Inspect` | `A: Release + Inspect` | 转发观察，不授予变更根的访问权 | present | exported | unspecified | K-TAG26,K-TRANSFER26,K-PIPE26 | DOMAIN-ENDPOINT,INSPECT-TREE | SAFE-CORE |
| K32 | `DomainMember`、`prove_same_domain`、`SameDomain` | 封印成员、成员引用及 `dyn DomainMember` | O(1) 比较借用中的两个标记。None 仅未证；Some 仍需实际 owner 独占、当前请求与有效活块 | present | exported | unspecified | K-TAG26,K-TRANSFER26,K-PIPE26 | DOMAIN-PROOF,DOMAIN-TRANSFER,C5 | SAFE-CORE |
| K33 | `DomainMember for dyn Release` | 只保留 Release 能力 | 擦除后不能恢复同域证明，普通新包装也不自动继承 | absent | not-exported | n/a | K-DOMAIN | DOMAIN-PROOF | n/a |

## 可失败操作和错误所有权

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| K34 | `TryClone` | Sized | 关联错误；失败保源、不多留 owner，复制可共享存储；无防 panic 保证 | present | exported | unspecified | K-CLONE | CORE-RECOVERY | SAFE-CORE |
| K35 | `ViaClone::{new,get,into_inner}` | 包装无约束 | 显式包装、借用或取回值，不调用复制 | present | exported | unspecified | K-CLONE | CORE-RECOVERY | SAFE-CORE |
| K35C | `TryClone for ViaClone<T>` | T: Clone | 显式选择标准复制，Error=Infallible，用户 Clone 仍可 panic | present | exported | unspecified | K-CLONE | CORE-RECOVERY | SAFE-CORE |
| K35D | `panic_report::{PanicReport, PanicCause, Site, DescribePanic}` | panic-report；默认关闭 | 有界自含原因。仅已投影的固定字段交付格式化，不读取用户 Debug/Display。见 [AX-1010](../decisions/AX-1010-panic-reports.md)。 | present | exported | experimental | K-CLONE,K-ERR | CORE-ERROR,CORE-RECOVERY | SAFE-CORE |
| K36 | `Clone for T: TryClone` | Core 直接依赖 | 不自动赋予任意 T 标准 Clone；门面的 PanicClone 是另一种显式包装 | absent | not-exported | n/a | K-ROOT,K-CLONE | CORE-RECOVERY | n/a |
| K37 | `AllocatorAware::allocator` | Allocator: Release | 仅借出存储的句柄，不证明同域 | present | exported | unspecified | K-CLONE | DOMAIN-PROOF | SAFE-CORE |
| K38 | `TryCloneIn::try_clone_in` | AllocatorAware，目标 B: Release | GAT Cloned<B> 随目标域重绑定；失败清目标保源，可能消耗 B，不要求源句柄可 Clone | present | exported | unspecified | K-CLONE | CORE-RECOVERY | SAFE-CORE |
| K39 | `TryFromBorrowedIn`、`BuildInError` | Borrow + BorrowMut，A: Release | 借入源不改；失败可取回原句柄和 ReserveError | present | exported | unspecified | K-CLONE,K-BUILD | CORE-RECOVERY | SAFE-CORE |
| K40 | `NewIn::new_in` | AllocatorAware + Sized | 接管给定句柄，空构造不申请存储 | present | exported | unspecified | K-PUSH | CORE-RECOVERY | SAFE-CORE |
| K41 | `TryWithCapacityIn` | NewIn | 至少预留指定容量；失败可消耗新句柄 | present | exported | unspecified | K-PUSH | CORE-RECOVERY | SAFE-CORE |
| K42 | `TryReserve::try_reserve` | 基础 | 追加容量按元素计，字符串按字节；Err 保留原内容和容量 | present | exported | unspecified | K-PUSH | CORE-RECOVERY | SAFE-CORE |
| K43 | `TryPush`、`TryPushFront`、`TryPushBack`、`PushError` | 三个独立 trait | 失败不改集合，into_value 取回拒绝值；char 另有 into_character | present | exported | unspecified | K-PUSH,K-ITEM | CORE-RECOVERY | SAFE-CORE |
| K44 | `TryInsertAt`、`InsertError`、`InsertErrorKind` | 按元素索引 | 合法 0..=len；失败返原值，并区分越界的 index/len 与 Reserve | present | exported | unspecified | K-PUSH,K-ITEM | CORE-RECOVERY | SAFE-CORE |
| K45 | `TryExtend::try_extend` | `&mut I`，I: Iterator | 首个 None 停止；保留成功前缀含已提交替换，返失败项，迭代器在它之后，不要求默认句柄 | present | exported | unspecified | K-ITER,K-ITEM | CORE-RECOVERY | SAFE-CORE |
| K46 | `TryFromIterIn::try_from_iter_in`、`RecoverBuild`、`CollectError`、`CollectParts` | AllocatorAware + Sized，显式句柄 | 消耗输入；Error<I> 可拆为错误、带句柄的部分集合、失败项和余迭代器。仅首次 next 前失败可无失败项 | present | exported | unspecified | K-ITER,K-COLLECT | CORE-RECOVERY | SAFE-CORE |
| K47 | `TryFromIterIn::try_from_iter` | 同 K46 且 Self::Allocator: Default | 用所选句柄类型的默认值，失败恢复同显式入口 | present | exported | unspecified | K-ITER | CORE-RECOVERY | SAFE-CORE |
| K48 | `TryNewIn`、`BuildError`、`BuildParts` | A: Release | 单值构造失败可取回值、句柄和 ReserveError | present | exported | unspecified | K-ITER,K-BUILD | CORE-RECOVERY | SAFE-CORE |
| K49 | `TryDowngrade`、`RefCountError` | 强句柄 | 弱计数溢出不增加票 | present | exported | unspecified | K-ITER,K-ITEM | CORE-RECOVERY | SAFE-CORE |
| K50 | `TryUpgrade`、`RefCountError` | 弱句柄 | 过期 Ok(None)，强计数溢出 Err，均无新增 owner | present | exported | unspecified | K-ITER,K-ITEM | CORE-RECOVERY | SAFE-CORE |
| K51 | `MapBuildError<E>` | 基础 | Reserve 与 Element 分开；源逻辑下标和 cause 保留，已建目标前缀按 owner 清理。 | present | exported | unspecified | CAPMAP,CAPMIRI | CORE-RECOVERY | SAFE-CORE |
| K51-MAP | `TryMapIn::{try_map_in,try_map_with_policy_in}` | AllocatorAware，B: Release，无 Clone bound | 目标元素 U 与分配器 B 同时重绑定；known 默认，显式策略可选。先完成外层预留，逐项映射等长逻辑序列；不冒充 Clone。 | present | exported | unspecified | CAPMAP,CAPMIRI,CAPABI | CORE-RECOVERY | SAFE-CORE |
| K51-DEFAULT | `TryDefaultIn / TryDefault` | NewIn blanket；单值 owner 明确实现；默认入口另需 DefaultAllocator: Default | 不要求 AllocatorAware；空构造 Infallible，单值失败交回已构造值、原句柄和原错误。不会替类型选择系统堆。 | present | exported | unspecified | CAPDEFAULT,CAPABI | CORE-RECOVERY | SAFE-CORE |

能力覆盖：Vec/ThinVec/VecDeque 为等长映射；链表、堆、String、BitVec、键值及身份结构
不强套映射 trait。NewIn 的已有集合（含显式 builder 类型的 IndexMap 与上述未计量 Hash）自动
提供 TryDefaultIn；单值 Box/Rc/Arc 明确返 BuildError，Weak、Cow、Graph、Regex 不引入模糊
默认内容。SlotMap 收集保留实际拒绝值和余流，Forest/Graph 无平坦值流收集；
这不追加丢弃键的标准 Extend。早前回调复制名 `try_clone_by_in` / `CloneBuildError` 已移除，
迁移为 `try_map_with_policy_in` / `MapBuildError`，普通 TryClone 和 TryCloneIn 不移除。

## 预算端口

这些是 Core 的类型与操作，不包含具体共享账本。`BudgetCharge` 构造器不执行准入。

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| K52 | `BudgetAxis::all`、`BudgetCut`、`BudgetKind::CUT`、`Endpoint / Rebuild / Lease / Page / Metadata / Vm / Transaction` | 基础 | 七轴按固定次序检查，Blocks 按个计，其余按字节。七类角色封印，不能据端口判断分配域 | present | exported | unspecified | K-BUD | BUDGET-AXES,BUDGET-PORT | SAFE-CORE |
| K53 | `BudgetCharge::{zero,overlap,transient,rebuild,storage,metadata,vm,get,checked_add,supported_by}` | 基础 | 逐轴合并，溢出 None；按非零分量检查角色覆盖，重叠维度不是物理总和 | present | exported | unspecified | K-BUD,K-Q | BUDGET-AXES | SAFE-CORE |
| K54 | `BudgetError::alloc_error` | 基础 | Limit 与 Closed 映为 QuotaExceeded，UnsupportedCoverage 映为 UnsupportedLayout，元数据耗尽与损坏保类；投影丢失不足轴细节 | present | exported | unspecified | K-BUD,K-Q | BUDGET-ERROR,CORE-ERROR | SAFE-CORE |
| K55 | `BudgetPort<K>::try_hold`、`Driver`、`corrupt` | K: BudgetKind，含 `&P` 转发 | unsafe trait；整向量一次预占或拒绝，损坏阻断新准入但不阻断清理 | present | exported | unspecified | K-PORT,K-Q | BUDGET-PORT | SAFE-CORE |
| K56 | `Reservation::{from_admitted,mark_started,settle_parts,commit_all,confirm_unused}`、`HoldDriver / Terminal / Settlement / SettlementOutcome` | D: HoldDriver | 仅 unsafe 已准入唯一驱动可签发原票；不可重用的终止命令。开始后未定隔离，各轴按原额判定四种不可重试处置 | present | exported | unspecified | HOLD-AXES,HOLD-EXT,K-PIPE26 | BUDGET-HOLD | SAFE-CORE |
| K57 | `BudgetPort::release` | K: BudgetKind | unsafe；本账户仍持有该精确份额，且对应资源已确认归还 | present | exported | unspecified | K-PORT,K-Q | BUDGET-HOLD | SAFE-CORE |
| K58 | `BudgetPort::quarantine` | K: BudgetKind | unsafe；将仍属本方的确切份额从持有转隔离，不退款 | present | exported | unspecified | K-PORT,K-Q | BUDGET-HOLD | SAFE-CORE |
| K59 | `BudgetPort::resolve` | K: BudgetKind | unsafe；只处置已确认去向的原隔离额，仍持有则转回，否则归还 | present | exported | unspecified | K-PORT,K-Q | BUDGET-HOLD | SAFE-CORE |
| K60 | `Unmetered: BudgetPort<K> + HoldDriver` | 所有 K: BudgetKind | 显式不计量的零大小策略，操作不证明覆盖或余量 | present | exported | unspecified | K-PORT | BUDGET-PORT | SAFE-CORE |

## 观测和事件

I = 本包 `inspect-ext`，E = 本包 `diagnostic-events`。两者独立。
高频事件采集的实验性与通用描述符可导出是不同问题。

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| K61 | `MemoryStats::from_parts`、各字段读取器、`MemoryStatsParts` | 基础 | 活跃请求字节、块数、保留、预留、提交、峰值及失败次数各自可缺席；另报饱和，不能把未知记成零 | present | exported | unspecified | K-OPT,K-TEST | INSPECT-VALUES | SAFE-CORE |
| K62 | `Inspect::inspect`、`InspectNode`、`InspectNodeIndex`、`InspectCounter`、`InspectCounterSpec`、`InspectReport` | 基础，含两种引用转发 | 安全 trait；一次输出内的坐标和可见前缀，不提供所有权或跨捕获身份 | present | exported | unspecified | K-TREE,K-TEST | INSPECT-TREE | SAFE-CORE |
| K63 | `InspectOutput::{new,capture,report,node,nodes,counter,counters,push_node,push_counter,push_indexed_counter}`、`InspectOutputError` | 基础 | 先检查两区均全 None；多次捕获追加，节点与计数独立截断，父下标必须在已有前缀中 | present | exported | unspecified | K-TREE,K-TEST | INSPECT-TREE | SAFE-CORE |
| K64 | `InspectableRelease` | Release + Inspect + ?Sized | blanket 组合，可作单一 dyn 入口，不附加维护能力 | present | exported | unspecified | K-CLONE | INSPECT-TREE,CORE-CAPABILITY | SAFE-CORE |
| K65 | `InspectOutput::inspect_protected` | 未开 I | 普通转发，调用方负责持锁 | present | exported | unspecified | K-TREE | INSPECT-COST | SAFE-CORE |
| K65I | `InspectOutput::inspect_protected` | I | 在 fast-only 下访问子树；调用方负责持锁 | present | exported | unspecified | K-TREE,K-DIAG | INSPECT-COST | SAFE-CORE |
| K66 | `D::{MetricDef,MetricShape,Kind,Unit,Axis,Period}`、根 `diagnostic_metrics!` | I | 两段 ASCII 命名总长至多 96，revision 非零，选择时校验；宏生成 v1 静态定义 | present | exported | unspecified | K-METRIC,K-DIAG | INSPECT-DETAIL | SAFE-CORE |
| K67 | `D::{DiagnosticRequest,DiagnosticError}`、`InspectOutput::with_diagnostics` | I | 第三区全 None；显式选择至多 32 个指标与 8 个不同二次幂对齐值。拒绝无效和重复；cheap 不是空选择 | present | exported | unspecified | K-SELECT,K-DIAG | INSPECT-DETAIL | SAFE-CORE |
| K68 | `D::{Diagnostic,DiagnosticReport,Reading,Reason,Window,Coverage}`、`InspectOutput::{diagnostic_report,diagnostics,alignments}` | I | 区分 Exact、Bounds、LowerBound、Estimate、Saturated、Unavailable；覆盖和时间窗口另列。只读已发布前缀 | present | exported | unspecified | K-METRIC,K-SELECT,K-DIAG | INSPECT-DETAIL,INSPECT-VALUES | SAFE-CORE |
| K69 | `D::{Cost,Batch}`、`InspectOutput::{wants_any,requested,class_fits,prepare,record}` | I | 选择检查不授权扫描；prepare 预扣工作量，拒绝时有空间才发 ScanDenied。scalar、indexed、counts、write 整批发布，放弃不退扫描量 | present | exported | unspecified | K-COST,K-DIAG | INSPECT-COST | SAFE-CORE |
| K70 | `D::FastOnly`、`InspectOutput::fast_only` | I | 暂限固定工作，嵌套不放宽；遗忘护栏也不能取得更高扫描权限 | present | exported | unspecified | K-COST,K-DIAG | INSPECT-COST | SAFE-CORE |
| K71 | `D::AtomicEvent::{empty,add,read}` | I 且 target_has_atomic="ptr" | 无需 E。最多四次 Relaxed 更新；丢计降为下界，溢出粘滞；独立读数并非同刻 | present | exported | unspecified | K-METER,K-DIAG | INSPECT-DETAIL | SAFE-CORE |
| K72 | `D::AtomicEvent` | I 且无 ptr 原子 | 该名字受 cfg 排除；thumbv6m 上本包本身仍可编译 | present | not-exported | unspecified | K-METER,K-THUMB | INSPECT-DETAIL | SAFE-CORE |
| K73 | `EventCount::{ZERO,add,observe_peak,value,overflowed}` | E | 本地计数或峰值，恰好 MAX 不标溢出，实际溢出粘滞 | present | exported | experimental | K-LOCAL,K-EVENT | INSPECT-VALUES | SAFE-CORE |
| K74 | `From<EventCount> for D::Reading` | I 且 E | 溢出转为 Saturated，否则 Exact | present | exported | experimental | K-METRIC,K-ALL | INSPECT-DETAIL | SAFE-CORE |
| K75 | `diagnostics`、`diagnostic_metrics!` | 未开 I | 默认和只开 E 都没有扩展模块或声明宏 | present | not-exported | unspecified | K-ROOT,K-METRIC | INSPECT-DETAIL | SAFE-CORE |
| K76 | `EventCount` | 未开 E | 只开 I 不导出局部计数器 | present | not-exported | experimental | K-LOCAL | INSPECT-VALUES | SAFE-CORE |

## 归档与验证范围

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| K77 | `allocx_core` 的包内编译输入 | 独立归档，宿主默认 | `src/invariants.md` 随包，实际打包并通过 Cargo 解包编译验证。未声明其他包或其他目标可发布 | present | exported | unspecified | K-DOC,K-PKG,K-TPKG | CORE-CAPABILITY | SAFE-CORE |

实现和测试分开记录。`344263e` 的旧文档入口依赖包外文件，打包后的验证失败；
证据 K-DOC-OLD 保留上述失败记录。`0b31a08` 的独立归档含 18 个文件，实际验证通过。此差异只涉及编译输入，不将历史失败改为通过。
历史基线 `0b31a08` 的 Core 默认 23 项、全特性 32 项（均含文档用例），两次有重叠，不能相加。
当时单独启用 I、E 也分别运行；裸机只交叉编译。证据列指向相关用例或源码，不代表所有分支均被触发。

候选实现 `8e6781e`：宿主 rustc 1.100.1，Core 独立打包 20 文件并通过验证。严格来源 Miri 0.1.0（995a63205e）在不忽略泄漏的设置下通过 16 项；未宣称其他平台运行通过。

| evidence_id | source | kind | target | command | revision | result |
| --- | --- | --- | --- | --- | --- | --- |
| CAPMAP | `crates/allocx-vec/tests/vec.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked --workspace --all-features` | 79ece54e220eabb845ed956b34fb6e850c2dc995 | pass |
| CAPMIRI | `crates/allocx-vec/tests/vec.rs` | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked -p allocx-vec --all-features --test vec --test ranges` | 79ece54e220eabb845ed956b34fb6e850c2dc995 | pass |
| CAPDEFAULT | `crates/allocx/tests/default_owners.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx --features box,rc,arc,vec,indextree,indexmap --test default_owners` | 79ece54e220eabb845ed956b34fb6e850c2dc995 | pass |
| CAPABI | `scripts/check-fallible-traits.sh` | compile | x86_64-unknown-linux-gnu | `sh scripts/check-compile-fail.sh` | 79ece54e220eabb845ed956b34fb6e850c2dc995 | pass |
| PREFIX-MIRI | `crates/allocx-core/tests/contracts.rs` | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked -p allocx-core --all-features --test contracts` | c632bed4be2274efd2b5d69d38daa4af606d1ad7 | pass |
| PREFIX | `crates/allocx/tests/live_block_grant.rs`；`crates/allocx-core/tests/live_slot.rs`；`crates/allocx-vec/tests/ranges.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx-core -p allocx-vec -p allocx --all-features --test typed --test live_slot --test live_block_grant --test ranges --test vec` | c632bed4be2274efd2b5d69d38daa4af606d1ad7 | pass |
| GRANT | `crates/allocx/tests/live_block_grant.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx --all-features --test live_block_grant` | a50471c91be0725590a4f9ca13dee8e4f411c461 | pass |
| GRANT-MIRI | `crates/allocx/tests/live_block_grant.rs` | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked -p allocx --all-features --test live_block_grant` | a50471c91be0725590a4f9ca13dee8e4f411c461 | pass |
| SLOT | `crates/allocx-core/tests/live_slot.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx-core --all-features --test live_slot` | 189d192c4bb6b8d52c3260b342477dbb7333bfb1 | pass |
| SLOT-MIRI | `crates/allocx-core/tests/live_slot.rs` | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked -p allocx-core --all-features --test live_slot --test ownership` | 189d192c4bb6b8d52c3260b342477dbb7333bfb1 | pass |
| K-ROOT | crates/allocx-core/src/lib.rs:5-45,78-95; crates/allocx-core/Cargo.toml:12; crates/allocx/src/lib.rs:6,100-130; crates/allocx/Cargo.toml:49-53 | source-only | 通用 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| K-BASE | crates/allocx-core/src/contracts.rs:16-84; crates/allocx-core/src/contracts/error.rs:10 | source-only | 通用 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| K-ERR | crates/allocx-core/src/contracts/error.rs:28-348 | source-only | 通用 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| K-REL | crates/allocx-core/src/contracts.rs:90-226 | source-only | 通用 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| K-RANGE | crates/allocx-core/src/lib.rs:161-201 | source-only | 通用 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| K-OPT | crates/allocx-core/src/contracts.rs:228-433 | source-only | 通用 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| K-RAW | crates/allocx-core/src/ownership.rs:12-164,327-338 | source-only | 通用 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| K-MOVE | crates/allocx-core/src/ownership.rs:166-325 | source-only | 通用 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| K-PREFIX | crates/allocx-core/src/lib.rs:40-50; crates/allocx-core/src/prefix.rs:71-428 | source-only | 基础 | n/a | 8e6781ef98aa9e1caf4b131a17338e723dc3c975 | unknown |
| K-TPKG | crates/allocx-core/src/prefix.rs; crates/allocx-core/src/invariants.md | packaged | x86_64-unknown-linux-gnu | cargo package -p allocx-core --locked --offline | 8e6781ef98aa9e1caf4b131a17338e723dc3c975 | pass |
| OWNED-VALUE | `crates/allocx-box/tests/box.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx-box --test box` | a50471c91be0725590a4f9ca13dee8e4f411c461 | pass |
| OWNED-VALUE-MIRI | `crates/allocx-box/tests/box.rs` | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked -p allocx-box --test box` | a50471c91be0725590a4f9ca13dee8e4f411c461 | pass |
| K-PT | crates/allocx-core/tests/typed.rs; crates/allocx-core/tests/ownership.rs | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked -p allocx-core --test ownership --test typed` | 8e6781ef98aa9e1caf4b131a17338e723dc3c975 | pass |
| K-INIT | crates/allocx-core/src/ownership.rs:340-403 | source-only | 通用 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| K-DOMAIN | crates/allocx-core/src/domain.rs:10-176; crates/allocx-core/src/lib.rs:143-148 | source-only | 通用 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| K-CLONE | crates/allocx-core/src/capabilities.rs:13-89 | source-only | 通用 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| K-PUSH | crates/allocx-core/src/capabilities.rs:91-133 | source-only | 通用 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| K-ITER | crates/allocx-core/src/capabilities.rs:136-199 | source-only | 通用 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| K-ITEM | crates/allocx-core/src/recovery.rs:3-94 | source-only | 通用 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| K-BUILD | crates/allocx-core/src/recovery.rs:96-162 | source-only | 通用 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| K-COLLECT | crates/allocx-core/src/recovery.rs:165-242 | source-only | 通用 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| K-BUD | crates/allocx-core/src/budget.rs:7-105,178-291 | source-only | 通用 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| HOLD-AXES | `crates/allocx-quota/tests/budgets.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx-quota --test budgets` | 4671b412b00732305f2c844366089947bed6bb13145ebecf2fc18ef7e2902266 | pass |
| HOLD-EXT | `tests/traits-contract/tests/budget_driver.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked --manifest-path tests/traits-contract/Cargo.toml --test budget_driver` | 0fa6694dc6517bcff5f39a3bac8d9118ad99d9ee416535d65f540e33b8da4775 | pass |
| K-PORT | crates/allocx-core/src/budget.rs:107-176,294-347 | source-only | 通用 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| K-TREE | crates/allocx-core/src/inspect.rs:15-156,269-275,409-553 | source-only | 通用 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| K-METRIC | crates/allocx-core/src/metrics.rs:12-324 | source-only | inspect-ext | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| K-SELECT | crates/allocx-core/src/inspect.rs:158-245,556-625 | source-only | inspect-ext | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| K-COST | crates/allocx-core/src/inspect.rs:277-405,630-749 | source-only | inspect-ext | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| K-METER | crates/allocx-core/src/lib.rs:88-90; crates/allocx-core/src/metrics.rs:326-378 | source-only | inspect-ext 及 ptr 原子 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| K-LOCAL | crates/allocx-core/src/lib.rs:93-135 | source-only | diagnostic-events | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| K-TEST | crates/allocx-core/tests/contracts.rs:58-536 | native | x86_64-unknown-linux-gnu | cargo test --locked --offline -p allocx-core | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| K-OWNTEST | crates/allocx-core/tests/ownership.rs:142-516 | native | x86_64-unknown-linux-gnu | cargo test --locked --offline -p allocx-core | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| K-ZERO26 | `crates/allocx-core/tests/contracts.rs` | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked --target x86_64-unknown-linux-gnu -p allocx-core --all-features --lib --tests` | 5079fcafd91195c272db3e84e6ae471d43de6c82 | pass |
| K-BRIDGE26 | `crates/allocx-interop/tests/interop.rs` | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked --target x86_64-unknown-linux-gnu -p allocx-interop --test interop` | 5079fcafd91195c272db3e84e6ae471d43de6c82 | pass |
| K-TAG26 | `crates/allocx-testkit/tests/domain.rs` | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked --target x86_64-unknown-linux-gnu -p allocx-testkit --test domain` | 5079fcafd91195c272db3e84e6ae471d43de6c82 | pass |
| K-TRANSFER26 | `crates/allocx-deque/tests/transfer.rs` | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked --target x86_64-unknown-linux-gnu -p allocx-deque --test transfer` | 5079fcafd91195c272db3e84e6ae471d43de6c82 | pass |
| K-PIPE26 | `crates/allocx/tests/core_pipeline.rs` | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked --target x86_64-unknown-linux-gnu -p allocx --no-default-features --features quota,slab,interop --test core_pipeline` | 5079fcafd91195c272db3e84e6ae471d43de6c82 | pass |
| K-DOMTEST | crates/allocx-testkit/tests/domain.rs:62,194,201 | native | x86_64-unknown-linux-gnu | cargo test --locked --offline -p allocx-testkit | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| K-XFER | crates/allocx-deque/tests/transfer.rs:155,203,225,259 | native | x86_64-unknown-linux-gnu | cargo test --locked --offline -p allocx-deque --test transfer | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| K-Q | crates/allocx-quota/tests/budgets.rs:31,73,114,145,169 | native | x86_64-unknown-linux-gnu | cargo test --locked --offline -p allocx-quota --all-features | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| K-ALL | crates/allocx-core/tests/diagnostics.rs:45; crates/allocx-core/src/lib.rs:206 | native | x86_64-unknown-linux-gnu | cargo test --locked --offline -p allocx-core --all-features | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| K-DIAG | crates/allocx-core/tests/diagnostics.rs:45,94,163,190,212,250,323 | native | x86_64-unknown-linux-gnu | cargo test --locked --offline -p allocx-core --features inspect-ext | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| K-EVENT | crates/allocx-core/src/lib.rs:206 | native | x86_64-unknown-linux-gnu | cargo test --locked --offline -p allocx-core --features diagnostic-events | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| K-THUMB | crates/allocx-core/src/lib.rs:88 | compile | thumbv6m-none-eabi | cargo check --locked --offline -p allocx-core --all-features --target thumbv6m-none-eabi | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| K-DOC-OLD | crates/allocx-core/src/lib.rs:3 | packaged | x86_64-unknown-linux-gnu | cargo package -p allocx-core --locked --offline | 344263e4065a6a0e951ebc31ab685a94476e7c8a | fail |
| K-DOC | crates/allocx-core/src/lib.rs:3; crates/allocx-core/src/invariants.md:1 | source-only | 通用 | n/a | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | unknown |
| K-PKG | crates/allocx-core/src/lib.rs:3; crates/allocx-core/src/invariants.md:1 | packaged | x86_64-unknown-linux-gnu | cargo package --locked --offline -p allocx-core | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |

HOLD-AXES 与 HOLD-EXT 的 revision 为对应测试源文件的 SHA-256。

本页安全列如列出 `SAFE-CORE`，指[组件论证与缺口](../safety/core.md#SAFE-CORE)，不是单项安全签收。


## 集合能力的本轮验收

生产与测试快照 `79ece54e220eabb845ed956b34fb6e850c2dc995`，home-7950x，
Rust 1.100.1。原生工作区 default 996 / all-features 1,325 项（含 doc-test）全部通过；
默认与全特性 Clippy、fmt、Rustdoc、独立 capability 正反编译、既有 panic/Serde 特性隔离、
无隐式堆链接四组合均通过。cargo-cop 0.3.32 返回 0，0 errors、0 visible warnings，
161 条规则配置下抑制的警告，报告为 partial，不能说每处语法都得到完整解析。

严格来源 Miri：x86_64/i686 各 33 项 Vec（含 ranges）、8 项 default/collect、5 项 duplicate，
以及 6 项 ThinVec/VecDeque 映射（x86_64 用各叶清单直接执行；i686 用同一测试源码及
生产依赖的独立清单，避开与映射无关且不支持 i686 的现有 parking-mutex 开发依赖）；
x86_64 另有 20 项真实 Buddy/Slab/Quota 票据集成用例。不是其他系统原生运行证据。
thumbv6m、i686、aarch64 GNU/Android、x86_64 musl/Windows MSVC 只执行生产交叉 check；
Arc 的无原子导出拒编由独立编译失败探针验证。SlotMap、ThinVec 与 Swiss 标量/SIMD/Chained
既有 smoke verify 8 路结果通过协议核验；只验证运行/输出，没有作吞吐或性能达标宣称。

具体日志可由上述命令复现。前述测试只验证既有容器和给出的自动化边界，不替代第三方安全
trait 或 allocator 域承诺，也不为未知机器上的原生运行背书。

## AX-1009 的一次发布构建对照

`7292760` → `5079fca`，Linux x86_64 / Ryzen 9 7950X / Rust 1.100.1，Release。以下不是平台契约。
固定 CPU14，A/A 与 B/B 独立校准，三种子各 8 对交错 A/B；20 个原始格每臂 ≥60 ms，共 2,880 臂。
另测三种实际端点、六个角色、同域/异域各半的 1,024 项顺序，两个附加格每臂 ≥40 ms、共 288 臂。
每个进程均检查校验值并退出 0。比率是候选/基线；1.05 是预注册的普通路径 95% 配对区间上界门槛，不是零化收益门槛。

| 路径 | 耗时比 | 解释 |
| --- | ---: | --- |
| 24 B 普通申请+归还（具体 / 动态） | 1.0002 / 0.9997 | 分别为 [0.9997,1.0007] / [0.9899,1.0068]。 |
| Book 全额 / 部分结算 / 拒绝 | 0.8116 / 0.8243 / 0.8777 | 保留所有轴和归属检查，不把减少检查当作优化。 |
| 混合擦除查询 / 链表往返 | 0.9954 / 0.9709 | 独立链接产物曾观察到查询比 1.1011；即便源码一致，不能将当前结果推广至所有客户端布局。 |
| 96 B 复用块：仅发还 / 首读 / 首写 | 1.3839 / 1.3505 / 1.3794 | 本机小块变慢；原生零签发不保证快于发还+显式清零。 |
| 2 MiB 新映射：仅发还 / 首读 / 首写 | 0.0090 / 0.4657 / 0.9795 | 仅发还的次缺页约 513→1；首写仍约 513。不能把延迟触页算成不再付费。 |

14 个普通保护格和正式构建的两个附加格均低于预定上界。不同版的布局敏感性试验不能并入这些样本。
在本目标，LiveBlock / LiveSlot 各 32 B，Book 票 96 B，Unmetered 票 0 B，均未增大；普通及带标签同域句柄均为 8 B。
