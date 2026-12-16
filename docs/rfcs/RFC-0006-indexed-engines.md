# RFC 0006：有界索引、分段引擎与 Arena 作用域

**范围**：替代 RFC 0002 §8 的单段限定、RFC 0004 §§6–7 的单根/扫描策略，保留 Core C1–C11 与 RFC 0005 §11 的租约和 VM 边界。此处的“动态”指在显式预算内按需取还稳定租约，不是无上限申请。

## 迁移与容量

| 入口 | 语义 |
| --- | --- |
| `Buddy::try_new_in(source, geometry, Inline::<N, MAP, K>::new())` | 首根立即获取；预留 N 个槽、每槽 MAP 字节、K 个链头。N 必须与 geometry 相同。内联预算不足在访问来源前报 MetadataExhausted。 |
| `Buddy::try_new_in(source, geometry, Borrowed::<Native>::new(bytes))` | 独占调用方提供的对齐表区；超出部分不使用，关闭时归还完整切片。 |
| `Buddy::try_new_in(source, geometry, Allocated::<_, Native>::new(a))` | 在独立的显式 `Release` 分配域一次申请整个表区。扩根、归还和重新增长都不再申请元数据。 |
| `Slab::try_new_in(upstream, options)` | 仍接受 Release，默认 `Inline<16>`。改用 `Slab::try_indexed_in(upstream, options, policy)` 可显式更换预算或借用表区。 |
| `WindowSlab::try_in_window(source, start, options, policy)` | 需要 facade 的 `slab-window` 或单 crate 的 `window`。编号窗口为从 start 开始的 N 个页位；start 按页长 P 对齐，窗口末端必须可表示。 |
| `Arena::try_new_in(source, request, policy)` | 单段仍支持非自然对齐的 caller buffer，使用实际租约长度。 |
| `Arena::<_, _, N>::try_chunked_in(source, order, policy)` | 初始一段，最多 N 段。每段申请大小和对齐均为 2^order；超出单段大小或对齐上限报 UnsupportedLayout，请显式路由大对象。 |

Arena 仍使用内联数组。BufferSource 同时只发一个租约，不能以第二次申请拆分已借出的尾部。后端可选 VmSource、NumaVmSource 或自有多租约来源，均无全局堆回退。

## Slab：目录与页内位图

按《allocx Slab：先拆掉窗口的空目录，再给页内找槽设上界》重构。原 `Slab<A, N>` 改为 `Slab<A, Inline<N>>`；窗口使用独立的 `WindowSlab<S, Inline<N>>`。以下类型均来自 `allocx_slab`（facade 的 `allocx::slab`），不是 Buddy 的同名策略。索引、策略和几何在绑定时确定。旧页头不能直接重解释；升级、调大 N 或切换策略须在没有活槽时关闭重建。

- **通用目录**保留每页原始指针，复用全域精确页请求；完整页号、Patricia 分支、两组空闲栈都在表区，控制区只有一个 Directory。N 是同时登记的页数，最多 2³¹−1；普通实例的布局不再受 window 特性影响。
- **窗口**只保存原始 `Option<Extent>` 和三列队列链接，索引控制只存首个页号。无闲置 Patricia 列、构造临时分支、动态回调表或重复基址。N 覆盖从 start 开始的所有可能基址（含洞），最多 2³²−1；检查整段长度和右开端点。长租约可以跨过窗口末端；仅首 P 字节参与分配，尾部计入 retained，归还使用原始完整 Extent。
- **共同约束**：N 非零，N×每页槽数、表长和对齐可表示。页槽号和双向队列链接为 u32（全 1 留空），u8 标识 EMPTY、PARTIAL、FULL 或未登记。发布前检查长度、对齐、保留量及登记位置；拒绝的租约不写页头。已有部分页优先于空页；只有确需新页才检查预算并可能报 MetadataExhausted。上游取页期间发生重入释放时，原样退回多余页；该退回也可能重入，再次选页、选最低空槽。
- **绑定与核算**：`IndexedPlan::try_new(options, n)` 或 `WindowPlan::try_new(start, options, n)` 返回 `directory_layout()`、`page_layout()` 和容量。构造器重新验证。Inline 的 `metadata_layout()` 含表和控制区，不是整个 handle。实例的 `metadata_usage()` 分列最小表布局、实际预留、控制区、完整 handle、外置字节、容量、当前页和数据租约。持有量为 handle + external + retained，不能重复累加已内联的表和页内位图。Allocated 只知道请求，不声称知道后端取整、物理提交或 RSS。
- **存储**：`Inline::<N>::new()` 将定长列置于可移动 handle。大 N 优先选择 `Borrowed::new(n, bytes)`，传入独占、已对齐的 `&mut [MaybeUninit<u8>]`；未使用尾部不是额外页位。短一字节报 MetadataExhausted，错位报 UnsupportedLayout，不自动跳过前缀。两种策略均可使用安全构造器；无热路径扩表。
- **独立域**：`Allocated::new(n, r)` 指定显式 `R: Release`，通过 unsafe 的 `Slab::try_indexed_allocated_in` 或 `WindowSlab::try_window_allocated_in` 组合。调用方必须保证表区和完整数据租约在整个持有期不相交，所有权变动或析构不会破坏对方，元数据申请和释放不会回到当前 Slab 或同一非重入锁。两个不同类型、分配域或数值地址本身不能证明上述条件。构造时只申请一次，解绑向原端点按原指针和精确 request 释放一次；取回的令牌与新数据源组合时仍须重新证明。
- **恢复**：失败时 `SlabInitError::stage()` 标明阶段，`budget()` 给出容量、长度或对齐差额所需的两个值，`alloc_error()` 保留后端命名空间，`into_parts()` 取回双方。构造不取数据页。trim 到零保留目录；消费式 `try_into_parts()` 返回 `CloseOutcome::Busy(engine)`（有活槽，不先 trim）、`Failed(engine, error)`（保留进度）或 `Released((upstream, policy))`，外部策略可再调用 `into_buffer()` 或 `into_allocator()`。Drop 仅返还确认空闲的页；即使仍有活页，独立表区也只解绑一次，不猜测用户 payload。

设 W = usize::BITS，槽数 S。页内依次为一个 live 字、占用位图、零或多层可用摘要、对齐填充和槽。取满足「前缀对齐后偏移 + S×步长 ≤ P」的最大 S，按单调容量二分。底层 q₀ = ceil(S/W)；q₀ ≤ 2 时直接比较一到两个字，不加摘要，以免容量下降却不能减少最坏读取。否则 qᵢ₊₁ = ceil(qᵢ/W) 直到 qₕ = 1。底层 1 表示占用，末字无效位置 1；父位为 1 当且仅当对应子字还有可用槽，所有无效父位置 0。自根每次选最低可用位，最坏读 h+1 个字；更新仅在子字从满到可用或反向变化时传播，至多额外重读、回写 h 个摘要字。新页直接占用首槽，初始化成本另算。释放成本为目录定位加 O(1+h)，不是无条件单次写位。诊断中 `work()` 依次为释放定位探测、选槽读取，`diagnostics()` 另列传播、初始化和上下游计数。详见历史基准（记录已移除；见[现行规范](../benchmarks/README.md)）。

## Buddy：迁移与预算

破坏性替换 `Buddy<S, const N, const BYTES>`、双参数 `try_new_in`、`try_growing_in` 及静态 `metadata_layout()`；没有隐含的 1,024 B 默认容量。例：原 `Buddy<_, 4, 1024>` 在 64 KiB 根、16 B 最小块下迁移为：

```rust
use allocx_buddy::{Buddy, BuddyOptions, Geometry, Inline, Native};

let options = BuddyOptions { root_order: 16, min_order: 4 };
let geometry = Geometry::try_new(options, 4).expect("valid geometry");
let plan = geometry.metadata_plan::<Native>().expect("link and layout limits");
let a = Buddy::try_new_in(source, geometry, Inline::<4, 1024, 13>::new())
    .expect("four slots");
assert_eq!(a.metadata_usage().reserved_bytes, plan.layout.size());
```

单根 4 KiB / 64 KiB、最小块 16 B 可分别选 `Inline4K` 和 `Inline64K`。固定几何为根阶 H、最小阶 m、叶数 L = 2^(H−m)，有效阶数 K = H−m+1，每根至少 B = ceil((2L−1)/8) = max(1, L/4) 字节（整数除）。一次预留 N×B 而非活动根数 n×B；内联超配按真实 MAP 步长索引。阶掩码与链头同用 j−m 作为索引。根的实际长度可以超过 2^H，超长尾部只记入 retained，不扩大 capacity。

- **目录。** 依次布置 N 个完整可选租约、N 个活块计数、N 个完整键、N 个分支、两组 N 项空闲栈、K 个链头、N 份位图。叶和分支编号用 u32，高位标分支，所有位为 1 表示空，1 ≤ N ≤ 2³¹−1。原 Radix 的接口和 Arena 的容量约束不变。构造先检查 N×2^H、节点对齐与各列 Layout，再原地初始化；外部策略不在栈上构造完整表副本。热路径使用短借用类型化切片，Inline 不缓存自指针。
- **外部存储。** `plan.layout` 是要求的最小表区，`plan.offsets` 为相对偏移。Borrowed 的首地址必须直接对齐；若调用方需要裁切，应额外预留最多 align−1 B，自行用 `align_offset` 取对齐子切片。过短报 MetadataExhausted，错位报 UnsupportedLayout。Allocated 保留原分配器、返回指针和精确请求，即使首根失败也只归还一次；释放不使用上游的取整尺寸。上游须维持独占活区，配置者须保证元数据路由不回到正在构造的域或同一非重入锁。类型差异和地址比较都不证明独立。
- **链接。** 三种策略最后一个类型参数缺省为 Native（两个指针）。实验选项 Index16、Index32 同时改变头及节点链接。对槽 i、偏移 o，编号为 `(i << (H-m)) | (o >> m)`，全 1 留空。总叶位必须满足 N×L ≤ 2^q−1，且最小块要满足两个实际链接的尺寸、对齐。即使首根能放下，整个预算不能编码也报 UnsupportedLayout，不自动升级。解码核对活动租约、阶对齐与成员位；从对应基址派生指针，不用整数伪造 provenance。不会为邻接节点重复查索引。
- **错误与归还。** `BuddyInitError<S, M>` 的 `stage()` 区分元数据申请和数据租约失败，`alloc_error()` 保留后端命名空间；`budget()` 给出不匹配的数量、长度或对齐。`into_parts()` 取回两份输入。合法根数用尽且无适合的块才报 Exhausted。根发布失败先返还原租约，表区跟随其独立 owner 清理。Trim 到零保留表区。关闭用 `try_into_parts()`，成功得到 `SourceOutcome::Released((source, policy))`，再由 `into_buffer()` 或 `into_allocator()` 取回原物；有活块返回 `Busy(engine)`。Drop 只归还空根，不猜测 payload，也不因有活块漏还独立表区。改变根数、几何或编码需在无活块时关闭再重建。
- **计量。** `metadata_usage()` 分列策略、最小计划、实际预留、控制区、完整 handle、外部表字节、当前根数与数据租约字节。总逻辑占用为 handle + external + retained，控制区与内联表不重复累加。不把上游取整、物理提交或 RSS 当作已知。`diagnostics` 另有合并成员测试与显式查找分支计数。实测见历史基准（记录已移除；见[现行规范](../benchmarks/README.md)）。

## 引擎的保留量 R 和元数据 M

按《allocx 分层内存预算：分别限制客户请求、操作峰值与后端保留》§6.1 选择具体边界。以下适配器由调用者显式传入。不使用它们时，原引擎不新增票据、字段或动态申请。

| 控制对象 | 入口 | 准入单位与收费终点 |
|---|---|---|
| Buddy 根、Arena 段 | `allocx_source::BudgetedExtents::new(source, lease_port)` | [RFC 0002 §6.4](RFC-0002-bootstrap.md#64-分层预算扩展先证明上界再建立租约) 的整份租约，包括超长尾部；先按上界预占，按实际长度保留。首段、再次取段、增长共同经过。 |
| Buddy、Slab 目录 | 各自 crate 的 `BudgetedDirectory::new(policy, metadata_port)` | 绑定前按 `metadata_usage().reserved_bytes` 对应的实际空间预占 M；直至解绑。Inline 含超配的列及对齐，Borrowed 计整个独占切片，Allocated 用独立分配域的精确请求。 |
| 普通 Slab 页 | `allocx_slab::BudgetedPages::new(upstream, page_port)` | 调下游前同时取得 R=精确页请求与 M=`PageLayout::data_offset()`；后者含 live、位图、summary 及对齐间隙。不给上游未知的内部取整背书。 |
| WindowSlab 页 | `BudgetedPages::new(bounded_source, page_port)` | 需要 `BoundedExtentSource`。整份租约上界与同一页前缀一次准入，成功后 R 持有完整长度；尾部不扩大页布局。不能再给同一份租约叠一层 R。 |

示例（各端口来自调用方的明确账户）：

```rust
use allocx_core::{Lease, Metadata, Page};
use allocx_quota::{Book, BudgetLimits};
use allocx_source::BudgetedExtents;
use allocx_buddy::{Buddy, BudgetedDirectory as Roots, Inline4K};
use allocx_slab::{BudgetedDirectory as Slots, BudgetedPages, Inline, Slab};

let roots = Book::<2>::new(BudgetLimits::unlimited().with_retained(4096).with_metadata(1024));
let pages = Book::<2>::new(BudgetLimits::unlimited().with_retained(2048).with_metadata(1024));
let source = BudgetedExtents::new(source, roots.bind::<Lease>().expect("lease port"));
let table = Roots::new(Inline4K::new(), roots.bind::<Metadata>().expect("root directory port"));
let buddy = Buddy::try_new_in(source, geometry, table).expect("one 4 KiB root");
let upstream = BudgetedPages::new(&buddy, pages.bind::<Page>().expect("page port"));
let directory = Slots::new(Inline::<2>::new(), pages.bind::<Metadata>().expect("page directory port"));
let slab = Slab::try_indexed_in(upstream, options, directory).expect("1 KiB pages");
```

- **费用可以相交。** 页前缀已在 R.page 之内，两页本身也在 R.lease 的同一根里。页、根要使用不同保留边界的账本，不把数值相加。目录 M 不含控制字段、源句柄、账本、下游私有头；内联列已在 handle 中，不再按 handle 另收一次。Buddy 侧图按全部可容纳根一次绑定，空闲块内的侵入链接不再收费。
- **先校验，再收费。** 原始策略仍检查几何、独占切片长度和对齐；表位不足或短切片是 MetadataExhausted，真实字节限额不够才是 QuotaExceeded。元数据分配域必须始终与数据活区不相交且无递归锁环；预算端口不取代 Slab Allocated 构造器的 unsafe 证明。首根失败先恢复已绑定目录，独立域按原始指针及 request 接收后才退 M。构造错误与关闭结果都可用适配器的 `into_parts()` 继续取回策略及端口。
- **归还以实际接收为准。** 摘链、移除索引项、空页复用、用户 release 都不是外层退款点。重入导致多取的页或根、窗口发布失败的租约均先完整交还，再退对应费用；部分 trim 仅退已交还的单位。trim 到零仍持有目录 M，关闭或 Drop 解绑目录才退。未正常归还的活页不会随目录解绑自动退 R 或页前缀 M。
- **验收位置。** `allocx-buddy` 的 `tests/metadata.rs` 及库内部分 trim 故障测试，`allocx-slab` 的 `tests/{directory,slab}.rs` 覆盖单轴减一拒绝、超配、过长切片、空表再增长、窗口越界和重入退页期间的双账。具体值取目标平台布局，不硬编码指针宽度。

## 固定分片使用受控来源

启用 `allocx-shard/pools`（门面 `sharded-pools`）后，`FixedPools::<N>::try_buddy` 独占借入一段未初始化字节，跳过对齐前缀，检查 `65536 × N`、总跨度、缓冲长度和末地址。每片独占一个恰好 64 KiB、对齐 64 KiB 的切片，封闭构造 `BufferSource → Buddy<_, Inline64K> → AllocMutex`；根阶 16、最小阶 4、根数 1。请求 `try_slab` 则在 Buddy 和锁之间插入私有 `Slab`，默认目录最多 16 页。两者均不把一个尾段重复租给多个来源。工厂不接受调用方闭包或可替换的来源；构造中途失败只逆序销毁已建部分。

调用方预留 N × 65536 字节，首址未知时再留最多 65535 字节；不用的前后缀不交给引擎，整个缓冲区保持借用。窗口表、锁、引擎与内联元数据另计（栈上构造还要留出临时空间）。各片可按自己的地址范围归还或再取得根；单根配置不代表多根容量。Slab trim 的归还对象是片内 Buddy，不应同时累计页和其所属根，也不代表释放给 OS。详见 [RFC 0004 §9.5](RFC-0004-composition.md#95-allocx-shard选片与归属分离)。

## 索引与安全边界

- 新的 `allocx-index` 只用 core，不含 unsafe。Patricia 路径依分歧位严格下降，查找比较完整叶键，删除折叠父节点。键为地址右移 k，至多访问 D = usize::BITS − k 个分支和一个叶。三个引擎不把槽号交给客户；trim 独占且先摘掉索引和队列再复用槽，作用域期间不摘除入口段。没有跨回收周期的可用句柄，因此不需要可回绕的世代计数。若将来导出可缓存的槽号，必须重新设计世代协议。
- 只有合法的同域、精确请求、无活引用 release 才受 C5 保护。地址掩码只产生数字键。所有指针从原始上游页/租约基址派生，不靠地址相等构造 provenance，不试图验证任意外部指针。移动引擎只移动槽号、来源和目录，已借出存储不移动。Buddy 仅在来源和策略 owner 均 Send 时可 Send；Slab 要求上游与目录所有者均 Send，内部 RefCell 不允许直接 Sync；Arena 未扩大线程能力。
- 各引擎将来源与状态分开借用。调用上游时不持有引擎状态借用；嵌套分配在状态改变前得到 WouldBlock。重入释放仍可完成，获取返回后重新判断旧空间是否可用，未发布的新租约在不再需要或校验失败时原样归还。外层非重入锁不支持递归取锁。Release 不执行上游调用，无动态分配。默认 resize 仍按新申请、复制、旧释放处理。
- Buddy 的全域非空阶掩码选最小可用阶，每阶为跨根双链。根内偏移 o 在阶 j 的位号为 `2^(H−j)−1+(o>>j)`。置位当且仅当完整空闲块已入链；只有伙伴位置位才读取其链接。单层判定与移除 O(1)，全次分配/释放 O(D + H−m)。H 阶链也是空根队列，绝不跨租约合并。回收时清根位，所有子位已在合并中清掉。
- Slab 的空、部分、满三队列互斥。通用释放查 radix；窗口释放用 `((a & !(P−1))−start)/P` 直接查一个表项，核对保存的页基址和槽偏移。窗口可以有洞，不假定洞可访问。超窗租约按完整原值立即归还，失败不发布。
- Arena 栈顶 bump O(1)，分段释放 O(D)。只有满足下节条件的 `TailReclaim` 允许单块 release 退游标。无作用域时，分段模式尾部不够可在下一次分配时复用已全空的段；单段不因 live 归零自动整体重置。trim 可摘除空中段，reset 要求全局零活块，保留备用租约。used 为所有在用段游标之和，含 padding。capacity 不含超长尾部；Inspect.retained_bytes 和 Trim 报告包含实际持有、归还的整份租约。

## Arena：尾策略和完整 resize

依据《allocx Arena：让最后一块连续增长，让作用域只回收已归还的存储》。迁移有两处源代码变更：构造器末尾必传策略值；段数之前插入策略类型参数。原 `Arena<S, 4>` 改为 `Arena<S, Bump, 4>`，原 `Scope<'a, S, 4>` 改为 `Scope<'a, S, Bump, 4>`。只写 `Arena<S>` 仍表示单段 Bump。构造失败保留 source。没有运行期切换模式或默认升级为尾回收。

```rust
use allocx::arena::{Arena, Bump, TailResize, TailReclaim};

let simple = Arena::try_new_in(source_a, request, Bump)?;
let mut scratch = Arena::try_new_in(source_b, request, TailReclaim)?;
let parts = Arena::<_, _, 4>::try_chunked_in(pool, 12, TailResize)?;
```

| 尾策略 | resize | 单块 release |
| --- | --- | --- |
| `Bump` | 一律分配、复制指定范围、释放原块 | 只结束逻辑所有权；候选槽为 `()` |
| `TailResize` | 满足条件时同址伸缩，未命中才搬移 | 只减 live，撤销命中的候选 |
| `TailReclaim` | 同上 | 命中时额外回到分配前游标，含前置 padding |

- **只记一次。** 两种尾策略在整个 Arena 只存一个 `(slot, depth, before, start, request)` 候选，不在块前写头。成功分配覆盖它，命中 resize 只替换精确请求。必须是当前活动域、栈顶同槽、同地址、同请求且 `floor ≤ before ≤ start < start + size == cursor ≤ capacity`。这只是 C5 下的优化判断，不是所有权证明。若先分配 A、B 再释放 B，A 不再成为候选。先释放 A 也不会清掉 B 或让 B 退过自己的 before。
- **提交条件。** `Arena` 和 `Scope` 都覆盖 `Release::try_resize`。先检查挂起/来源重入门，分段请求再检查 `max(size, align) ≤ 2^order`。Core 的安全函数 `validate_resize_ranges` 检查两端、溢出和两组内部不相交；空区间可在界上。它不证明类型有效性。非空区间须全部同偏移，真实地址满足新对齐，新末端在本段内，`used - cursor + new_end` 可表示。指针从所持整份 extent 的基址重新派生，不扩大调用者的窄重借，也不创建覆盖整段的引用。因此不声明要求保留原 provenance 的 `InPlaceResize`。未映射字节不保证初始化。
- **未命中不是错误重试。** 地址不满足更严对齐、不是候选、本段放不下或发生重排（即使新旧尺寸相同），结束内部借用后，只通过原调用端点的 disjoint helper 完成完整映射。两段互换不能逐次 memmove；没有第二块时失败并保留旧值。帧内搬移不能绕过帧计数；成功时新请求成为唯一凭据，旧块释放不会删掉新候选。上游拒绝或账目矛盾直接返回错误，绝不改换域或缩小请求再试。尾判断之外，r 段映射校验一般 O(r²)，Vec 的单区间为 O(1)。
- **分段记账。** 每段 `0 ≤ cursor ≤ managed ≤ lease.len()`；used 是游标之和，含未退的洞；capacity 是 managed 之和，retained 为所有完整租约长度之和。先用栈顶后缀，再 SPARE；仅根分段模式可整段复用栈内 EMPTY，从 0 试 fit，成功才扣旧游标。来源回调期间不借用状态，禁止递归分配、resize、开帧，可独立释放。成功取段后必须重试原空间，若已够用则归还多取的完整租约。重新获取单段还须按新长度和地址计算。空段脱链不能影响另一段的活候选。尾回退不等于 trim，更不代表减少 RSS。

## 作用域

`arena.try_scope(|frame| …)` 独占真实 Arena；在回调内可用 `Vec::new_in(frame)`，并通过 `frame.try_scope` 嵌套。回调输出不依赖借用帧的生命周期。子帧活跃时，父域仍能逻辑 release，分配、resize（包括原尺寸）或开启兄弟帧返回 WouldBlock。只允许从当前尾部或追加的备用/新段分配，禁止重用已有栈段。父计数变化不被撤销。

隐藏的栈帧 guard 在正常返回和 unwind 时都检查独立活块计数及子帧阻断位。成功时只弹出本帧新增的段，恢复原游标及 used；工作量随新增段数增长。忘记带块的 owner 或漏还 raw block 时不回退，并向所有祖先传播阻断。返回 `ScopeOutcome::Rewound(value)` 或 `OutstandingAllocations(value)`，两者保留回调值。后者可能永久钉住相应段，不能用另一域补 release；`blocked_scopes()` 统计被阻断的帧数。高阶借用不阻止裸指针数值逃逸，不赋予越过其有效期的访问权。只有 typed owner 调用析构；reset、trim 和 guard 不猜测 T，不重放析构。没有可外传的 mark、提交或对象提升接口。

帧入口只存 `mark = (top, cursor, used)`。成功进入、退出（含 unwind、阻断）、reset 都清除候选，绝不从 mark 恢复候选或 live。入口段下界为 mark.cursor，新加段下界为 0；禁止帧内重排栈和原地复用旧空段，故无需扫描栈证明该下界。父帧在 0..32 的块即使在子帧第一次分配前归还，后者仍从 32 之后开始。若子帧忘记 Vec，父、子各记一次阻断，不能按总 live 差额抵消。阻断后可在保留的实际高水位之后继续分配或进入新帧，新帧只能退回自己的边界。

### 受限临时 Vec

`allocx` 同时开启 `arena` 和 `vec` 时（包括 `bootstrap`）可用以下完全安全的组合。不改变 Arena 或 Vec 的依赖关系。只开 `arena` 不会拉入集合。

```rust
let outcome = allocx::scratch::try_with_vec(&mut scratch, |v| {
    v.try_push(7_u32)?;
    v.try_push(11)?;
    Ok::<_, allocx::core::PushError<u32>>(v.as_slice().iter().sum::<u32>())
})?;
```

局部 owner 在库内，回调只能短借用带不变帧品牌的 `ScratchVec` 来预留、增删、清空或借用切片。没有 allocator、真实 Vec、裸块转交或提取迭代器。正常返回、业务错误与 unwind 都先销毁 owner，再由普通 guard 检查是否能回退。忘记操作视图只会忘掉借用；可带出 `pop` 得到的独立值，不能带出内部借用。不能承诺用户不会忘掉元素或析构必然全部完成。单次析构 panic 时 Vec 已先减长度，RawBuffer 仍释放 backing，不重试析构；双重 panic 和 abort 不保证继续清理。

实测成本与复现命令见 历史基准（记录已移除；见[现行规范](../benchmarks/README.md)）。

### Arena 回退与保留量

`BudgetedExtents` 同时覆盖单段与分段模式。段首次获取、增长、trim 后重取都必须先能证明最长租约；`try_reset`、尾块回收、正常 scope 回退都不减少 R。漏还或 `mem::forget` 保留原有祖先阻断和活段费用。Drop 不依据作用域已经退出就替未归还的租约退账。未能确认完成的操作允许保守隔离；必须同时检查账本上的 held、pending、uncertain，不能单靠引擎已注册字节推断可用额度。

## 回收协议

1. `try_trim(&mut self, target)` 返回下一层实际接收的完整单位。零目标无操作，允许最后一个完整单位超过目标。Buddy、Arena 可以退至零段，之后按原请求重取。Drop 仅归还无活块的单位，不尝试销毁未知 payload。
2. 对 `S: ReclaimFree`，Buddy/Arena 的 `try_reclaim_free` 仅转发到来源的显式维护操作。VmSource、NumaVmSource 的错误保留已完成进展；只处理 CommittedFree，绝不主动 decommit 活租约中的空洞。结果表示后端接受，不保证降低等量 RSS，不与上一层报告相加。
3. Buddy 按上节用 `try_into_parts`。Arena 的 `try_into_source` 消费引擎；`SourceOutcome::Busy(engine)` 保留仍有活块的域，`Released(source)` 返回已归还所有租约的来源。VM 调用者随后可原地 try_close；仅确认仍持有时可重试，所有权未知时来源封锁。ExtentSource 的 release_extent 仍须无分配、不失败、不 unwind。

4. 对 `S: PurgeStep`，Buddy/Arena 只在独占访问中转发 `try_purge_step`，不暴露任意可变的来源。NUMA 同样转发。引擎不自行提交、修复或触碰来源的隔离页。
5. 分根按 `metadata_plan` 预留全部目录、位图及索引，VM 另计最多根长减一页的对齐余量。16 MiB 总容量、16 B 最小块，单根/16×1 MiB/256×64 KiB 在仅一根存活时分别可交还 0/15/15.9375 MiB；每根都被钉住时均为 0。大于根的对象独立取得完整租约，绝不拼接。三种链接编码的空闲节点都可能驻留在租约内，单靠空闲位图不能证明可打洞。见 历史基准（记录已移除；见[现行规范](../benchmarks/README.md)）。

测试入口见 `crates/allocx/tests/vm_retention.rs`、`crates/allocx/tests/engines.rs`、三引擎和索引 crate 测试、`tests/compile-fail/arena-reset`。性能和验收数据见历史基准（记录已移除；见[现行规范](../benchmarks/README.md)）。

## 附录：有界引擎观察（`inspect-ext`）

所有数据来自一次非阻塞状态借用，忙时只报告 Busy。可选 `diagnostic-events` 仅给控制区增加局部历史或请求账，不给客户块加头，不挤占目录、位图或 extent 名额。

- **Buddy**：`largest_block_bytes` 用非空掩码；`free_blocks[order]` 用绝对字节阶，`free_block_bytes` 是各阶总和而非可拼接空间。根阶 H、阶 j 的位区间为 `[w−1, 2w−2]`，w = 2^(H−j)。预扣目录长度 + 已绑定根数 × 各阶触及的位图字节总和（相邻阶共享字节重复计）。两项共享一次扫描，临时计数至多 usize::BITS 个字，不走 intrusive 链。split/merge 按成功层数计；`engine-diagnostics` 下 membership checks 和 lookup branches 保留原义并另记逐字段溢出。
- **Slab**：预扣实际目录槽数，只读已发布页的 live 前缀，跳过窗口洞。六桶是 0、(0,25%]、(25%,50%]、(50%,75%]、(75%,100%)、100%，第一桶即空页。D 页、L 活槽、步长 T、每页 S 槽、原请求之和 R：空槽容量 = (DS−L)T，活槽内部碎片 = LT−R；无事件时只给 [L(T−slot_size),L(T−1)]。页前缀和页尾间隙另计。
- **Arena**：`used = live_request_bytes + padding_bytes + dead_bytes`，其中 dead 不含对齐。每段与 Mark 记录 padding；原地 resize 只改请求，TailReclaim 命中才撤销前置空隙。成功回滚恢复 Mark 的游标与 padding，不恢复父块可能已变的活请求。忘记的活块仍算 live；阻断仍向祖先传播，blocked_scopes 是历史帧数。padding/dead 共扫至多 N 个段槽，不可证时返回 InvalidState。
