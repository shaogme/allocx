# RFC 0006：有界索引、分段引擎与 Arena 作用域

**范围**：替代 RFC 0002 §8 的单段限定、RFC 0004 §§6–7 的单根/扫描策略，保留 Core C1–C11 与 RFC 0005 §11 的租约和 VM 边界。此处的“动态”指在显式预算内按需取还稳定租约，不是无上限申请。

## 迁移与容量

| 入口 | 语义 |
| --- | --- |
| `Buddy::try_new_in(source, geometry, Inline::<N, MAP, K>::new())` | 首根立即获取；预留 N 个槽、每槽 MAP 字节、K 个链头。N 必须与 geometry 相同。内联预算不足在访问来源前报 MetadataExhausted。 |
| `Buddy::try_new_in(source, geometry, Borrowed::<Native>::new(bytes))` | 独占调用方提供的对齐表区；超出部分不使用，关闭时归还完整切片。 |
| `Buddy::try_new_in(source, geometry, Allocated::<_, Native>::new(a))` | 在独立的显式 `Release` 分配域一次申请整个表区。扩根、归还和重新增长都不再申请元数据。 |
| `Slab::try_new_in(upstream, options)` | 仍接受 Release，默认最多 **16 页**。原来只受上游限制。更多页改用 `Slab::<_, N>::try_indexed_in`；目录满报 MetadataExhausted。 |
| `Slab::<_, N>::try_in_window(source, start, options)` | 需要 facade 的 `slab-window` 或单 crate 的 `window`。编号窗口为从 start 开始的 N 个页位；start 按页长 P 对齐，窗口末端必须可表示。 |
| `Arena::try_new_in(source, request)` | 单段仍支持非自然对齐的 caller buffer，使用实际租约长度。 |
| `Arena::<_, N>::try_chunked_in(source, order)` | 初始一段，最多 N 段。每段申请大小和对齐均为 2^order；超出单段大小或对齐上限报 UnsupportedLayout，请显式路由大对象。 |

Slab 和 Arena 仍使用 const 泛型内联数组，其 `metadata_layout()` 返回目录、链接、状态计数及侧位图的布局，不包含 source、配置、借用标志或页内 metadata。完整 handle 成本用 `size_of` 另测。N 很大时检查线程栈预算；窗口特化直接用页号作为描述符号，当前与通用路径共享结构，仍预留未用的 radix 数组。BufferSource 同时只发一个租约，不能以第二次申请拆分已借出的尾部。后端可选 VmSource、NumaVmSource 或自有多租约来源，均无全局堆回退。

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

- **目录。** 依次布置 N 个完整可选租约、N 个活块计数、N 个完整键、N 个分支、两组 N 项空闲栈、K 个链头、N 份位图。叶和分支编号用 u32，高位标分支，所有位为 1 表示空，1 ≤ N ≤ 2³¹−1。原 Radix 的接口和 Arena、Slab 的容量约束不变。构造先检查 N×2^H、节点对齐与各列 Layout，再原地初始化；外部策略不在栈上构造完整表副本。热路径使用短借用类型化切片，Inline 不缓存自指针。
- **外部存储。** `plan.layout` 是要求的最小表区，`plan.offsets` 为相对偏移。Borrowed 的首地址必须直接对齐；若调用方需要裁切，应额外预留最多 align−1 B，自行用 `align_offset` 取对齐子切片。过短报 MetadataExhausted，错位报 UnsupportedLayout。Allocated 保留原分配器、返回指针和精确请求，即使首根失败也只归还一次；释放不使用上游的取整尺寸。上游须维持独占活区，配置者须保证元数据路由不回到正在构造的域或同一非重入锁。类型差异和地址比较都不证明独立。
- **链接。** 三种策略最后一个类型参数缺省为 Native（两个指针）。实验选项 Index16、Index32 同时改变头及节点链接。对槽 i、偏移 o，编号为 `(i << (H-m)) | (o >> m)`，全 1 留空。总叶位必须满足 N×L ≤ 2^q−1，且最小块要满足两个实际链接的尺寸、对齐。即使首根能放下，整个预算不能编码也报 UnsupportedLayout，不自动升级。解码核对活动租约、阶对齐与成员位；从对应基址派生指针，不用整数伪造 provenance。不会为邻接节点重复查索引。
- **错误与归还。** `BuddyInitError<S, M>` 的 `stage()` 区分元数据申请和数据租约失败，`alloc_error()` 保留后端命名空间；`budget()` 给出不匹配的数量、长度或对齐。`into_parts()` 取回两份输入。合法根数用尽且无适合的块才报 Exhausted。根发布失败先返还原租约，表区跟随其独立 owner 清理。Trim 到零保留表区。关闭用 `try_into_parts()`，成功得到 `SourceOutcome::Released((source, policy))`，再由 `into_buffer()` 或 `into_allocator()` 取回原物；有活块返回 `Busy(engine)`。Drop 只归还空根，不猜测 payload，也不因有活块漏还独立表区。改变根数、几何或编码需在无活块时关闭再重建。
- **计量。** `metadata_usage()` 分列策略、最小计划、实际预留、控制区、完整 handle、外部表字节、当前根数与数据租约字节。总逻辑占用为 handle + external + retained，控制区与内联表不重复累加。不把上游取整、物理提交或 RSS 当作已知。`diagnostics` 另有合并成员测试与显式查找分支计数。实测见[布局、栈与延迟](../benchmarks/buddy-metadata.md)。

## 索引与安全边界

- 新的 `allocx-index` 只用 core，不含 unsafe。Patricia 路径依分歧位严格下降，查找比较完整叶键，删除折叠父节点。键为地址右移 k，至多访问 D = usize::BITS − k 个分支和一个叶。三个引擎不把槽号交给客户；trim 独占且先摘掉索引和队列再复用槽，作用域期间不摘除入口段。没有跨回收周期的可用句柄，因此不需要可回绕的世代计数。若将来导出可缓存的槽号，必须重新设计世代协议。
- 只有合法的同域、精确请求、无活引用 release 才受 C5 保护。地址掩码只产生数字键。所有指针从原始上游页/租约基址派生，不靠地址相等构造 provenance，不试图验证任意外部指针。移动引擎只移动槽号、来源和目录，已借出存储不移动。Buddy 仅在来源和策略 owner 均 Send 时可 Send；Slab 要求上游 Send，内部 RefCell 不允许直接 Sync；Arena 未扩大线程能力。
- 各引擎将来源与状态分开借用。调用上游时不持有引擎状态借用；嵌套分配在状态改变前得到 WouldBlock。重入释放仍可完成，获取返回后重新判断旧空间是否可用，未发布的新租约在不再需要或校验失败时原样归还。外层非重入锁不支持递归取锁。Release 不执行上游调用，无动态分配。默认 resize 仍按新申请、复制、旧释放处理。
- Buddy 的全域非空阶掩码选最小可用阶，每阶为跨根双链。根内偏移 o 在阶 j 的位号为 `2^(H−j)−1+(o>>j)`。置位当且仅当完整空闲块已入链；只有伙伴位置位才读取其链接。单层判定与移除 O(1)，全次分配/释放 O(D + H−m)。H 阶链也是空根队列，绝不跨租约合并。回收时清根位，所有子位已在合并中清掉。
- Slab 页内依次为 live 计数、整字位图、对齐 padding、槽。末字未用位初始化为占用；有空位时优先部分页，再复用空页，最后申请新页。页内最坏读取 ceil(槽数 / usize::BITS) 个字。空、部分、满三队列互斥。通用释放查 radix；窗口释放用 `((a & !(P−1))−start)/P` 直接查一个表项，核对保存的页基址和槽偏移。窗口可以有洞，不假定洞可访问。超窗租约按完整原值立即归还，失败不发布。
- Arena 栈顶 bump O(1)，分段释放 O(D)。单块 release 只减计数，不退游标。无作用域时，分段模式尾部不够可在下一次分配时复用已全空的段；单段模式仍须显式 reset 才重用旧位置。trim 可摘除空中段，reset 要求全局零活块，保留备用租约。used 为所有在用段游标之和，含 padding。capacity 不含超长尾部；Inspect.retained_bytes 和 Trim 报告包含实际持有、归还的整份租约。

## 作用域

`arena.try_scope(|frame| …)` 独占真实 Arena；在回调内可用 `Vec::new_in(frame)`，并通过 `frame.try_scope` 嵌套。回调输出不依赖借用帧的生命周期。子帧活跃时，父域仍能 release，分配或开启兄弟帧会被拒绝。只允许从当前尾部或追加的备用/新段分配，禁止重用已有栈段。父计数变化不被撤销。

隐藏的栈帧 guard 在正常返回和 unwind 时都检查独立活块计数及子帧阻断位。成功时只弹出本帧新增的段，恢复原游标及 used；工作量随新增段数增长。忘记带块的 owner 或漏还 raw block 时不回退，并向所有祖先传播阻断。返回 `ScopeOutcome::Rewound(value)` 或 `OutstandingAllocations(value)`，两者保留回调值。后者可能永久钉住相应段，不能用另一域补 release；`blocked_scopes()` 统计被阻断的帧数。高阶借用不阻止裸指针数值逃逸，不赋予越过其有效期的访问权。只有 typed owner 调用析构；reset、trim 和 guard 不猜测 T，不重放析构。没有可外传的 mark、提交或对象提升接口。

## 回收协议

1. `try_trim(&mut self, target)` 返回下一层实际接收的完整单位。零目标无操作，允许最后一个完整单位超过目标。Buddy、Arena 可以退至零段，之后按原请求重取。Drop 仅归还无活块的单位，不尝试销毁未知 payload。
2. 对 `S: ReclaimFree`，Buddy/Arena 的 `try_reclaim_free` 仅转发到来源的显式维护操作。VmSource、NumaVmSource 的错误保留已完成进展；只处理 CommittedFree，绝不主动 decommit 活租约中的空洞。结果表示后端接受，不保证降低等量 RSS，不与上一层报告相加。
3. Buddy 按上节用 `try_into_parts`。Arena 的 `try_into_source` 消费引擎；`SourceOutcome::Busy(engine)` 保留仍有活块的域，`Released(source)` 返回已归还所有租约的来源。VM 调用者随后可显式 try_close，在失败时取回来源重试。ExtentSource 的 release_extent 仍须无分配、不失败、不 unwind。

测试入口见 `crates/allocx/tests/engines.rs`、三引擎和索引 crate 测试、`tests/compile-fail/arena-reset`。性能和验收数据见[基准记录](../benchmarks/indexed-engines.md)。
