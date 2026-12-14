# 经典 B-tree crate 实施方案

- **状态：** `allocx-btree`、Map/Set API 和统一 benchmark runner 已实现；已补充[同构造、叶段游标与更新实测](../benchmarks/btree-leaf-runs.md)，正式 full/all 性能验收尚未完成。
- **目标：** 维护独立的 allocator-aware 经典 B-tree crate，提供 `BTreeMap` 与 `BTreeSet`，并以 RFC 契约和逐 workload 验收结果约束后续实现。
- **规范来源：** [RFC 0000 §11、§16.3–§16.4](../rfcs/RFC-0000-allocx.md)、[RFC 0003 §6、§15.2–§15.3](../rfcs/RFC-0003-collections.md)。本计划记录当前实现结构、验证要求和未决事项；规范冲突以 RFC 为准。

## 1. 实施方案

### Crate 边界

`allocx-btree` 是独立的 `no_std` crate，生产依赖只有 `allocx-core`，测试使用 `allocx-testkit`。节点由调用方显式提供并按值持有的 allocator handle 分配、释放；生产代码不依赖 Rust `alloc`、`std`、全局 allocator、B+ crate 或第三方树实现。Facade 的 `btree` feature 继续导出经典 B-tree；独立的 `allocx-bplus` 保持单独命名和 opt-in，不替代该入口。

### 节点与搜索

[节点字节预算与同树搜索实验](../benchmarks/btree-byte-budget/README.md)保留了可复现的独立度数、布局校验和本地筛选结果。尚无候选通过晋级条件，不改变以下生产契约。

采用经典内存 B-tree，键和值同时存放在内部节点和叶节点。生产最小度固定为 `t = 8`：节点最多 15 个 key/value，内部节点最多 16 个 child；非根节点至少 7 个 key/value。叶与内部节点分别按包含真实 padding 的精确 `Layout` 单独分配。`NodePtr` 仅为内部句柄，唯一拥有关系由 root、child slot 或暂存 guard 表达；节点不含 parent pointer 或 allocator clone，也不形成公开 ABI。

点查找在每个节点二分搜索。`SearchPath`、迭代器和析构遍历使用按可证明最大树高确定的固定容量，不临时堆分配。类型/布局容量计算使用 checked 操作，超限通过 `ReserveError` 返回。

### 修改与失败保证

普通更新和 Entry 共用借用式搜索路径，只有返回给调用者的 Entry 持有路径。插入先搜索并规划 split，再按需预留所有 sibling 和可能的新 root；只有所有比较与分配成功后才提交结构修改。资源失败返还输入 key/value，且保持树内容、root、len、height 和节点拥有关系不变。提交阶段不再调用 allocator、`Ord`、析构或用户回调。删除先完成比较和条目提取，再通过借位、合并与 root 收缩修复占用，不申请节点。

`BTreeSet` 复用 `BTreeMap<K, (), A>` 的节点和算法，不额外分配 value storage。重复插入和分配错误都显式返还未使用输入。

### API、迭代与清理

公开 Map/Set API、range 边界错误、`Borrow<Q>` 排序约束和输入所有权遵循 RFC 0003 §6。迭代按中序使用固定深度游标；普通迭代器支持双端和精确长度，range 支持双端。内部路径只记录父指针和 child 索引，叶内用逻辑槽区间推进；跨叶时交付一个真正的内部条目。`nth` 和 `nth_back` 能跳过整段，但没有子树排名信息，不能承诺对数复杂度。`IterMut` 只暴露 `(&K, &mut V)`。`try_clone_in` 保留源树形状，不调用 `Ord`，并用部分构造 guard 清理失败目标。

`clear` 先 detach root，再以固定深度 DFS guard 清理 owning child graph。用户析构 panic 时不继续调用其它用户析构；尚未处理的 payload 可以泄漏，但不得重复析构、重复释放或访问已释放节点。

### 接口对齐与迁移

[扩展契约](../rfcs/RFC-0003-collections.md#631-经典树公开接口扩展) 保留原有 `new_in`、`try_insert` 等调用，默认 Map/Set 公开固有方法各由 20/18 增至 30/28（另各有一个 `diagnostics` 方法）。`panic-api` 仅增补 trait 和 Entry 便利入口。下游原有扩展 trait 若同名，可用 `MyExt::keys(&map)` 指定原调用；两树同用时建议显式导入或为 `Entry` 等重名类型起别名。

- [entry.rs](../../crates/allocx-btree/src/entry.rs) 与普通插入共用搜索及分裂计划；查找与提交 O(h)，其中 h 为树高加一。分裂时跟踪新项最终位置，直到确定不再晋升。可恢复构建 O(n log(n+1))，失败项不包含在返回的剩余迭代器中。
- [iter.rs](../../crates/allocx-btree/src/iter.rs) 比较上下界游标在共同祖先的孩子编号和叶中位置，用节点与逻辑槽判相遇；可变范围只借出独立值槽。范围 O(h+k)，k 为返回数。消费迭代单步 O(h)，保留旧树直到剩余项被消费或释放。
- [filter.rs](../../crates/allocx-btree/src/filter.rs) 在保留项之间沿中序路径前进。删除时按从叶向上的下标记录间隙，左借、左合并修正位置，缩根后从新高度恢复；内节点删除还需跳过已访问的前驱。总 O(n+d·h)，d 为实际删除数，不重扫已保留前缀。Set 代数 O(n+m)，使用两份只读游标。
- [diagnostics.rs](../../crates/allocx-btree/src/diagnostics.rs) 只沿 owning 边遍历，记录叶/内节点载荷与孩子占用，不把内节点有效项算成副本。此快照与进程级累计计数独立。接口扩展不构成正式性能验收或替换底层实现的依据。

### 基准实施

统一入口为 [`scripts/bench-tree.py`](../../scripts/bench-tree.py)，通过 `--tree btree|bplus` 选择实现；每次运行只把所选 allocx 树与标准库配对。计时 workload 关闭 diagnostics，profile 和硬件计数单独运行。正式树 workload 共 139 项：69 项 standard、70 项 layout，包含 Map/Set 基础操作、共享 API、宽 key/value、昂贵 `Ord`、命中/未命中与多种 key/value layout。

### 源码对应关系

- [`lib.rs`](../../crates/allocx-btree/src/lib.rs) 定义 crate 边界和公开导出；[`map.rs`](../../crates/allocx-btree/src/map.rs)、[`set.rs`](../../crates/allocx-btree/src/set.rs) 实现集合 API。
- [`node.rs`](../../crates/allocx-btree/src/node.rs) 管理节点布局、allocator request、初始化状态和 tagged pointer；[`search.rs`](../../crates/allocx-btree/src/search.rs) 实现二分搜索与固定容量搜索路径。
- [`ops.rs`](../../crates/allocx-btree/src/ops.rs) 实现插入、分裂、删除、借位、合并和 root 收缩；[`ops/storage.rs`](../../crates/allocx-btree/src/ops/storage.rs) 管理 clone 与树析构 guard。
- [`iter.rs`](../../crates/allocx-btree/src/iter.rs) 实现固定深度双端迭代和范围游标；benchmark workload 分发在 [`collections.rs`](../../crates/allocx/benches/collections.rs) 与其 `collections/` 子模块中。

## 2. 验证要求

### 正确性与结构

- 对 Map/Set 做标准库差分和随机操作序列校验；结构检查覆盖 key 次序、节点占用、child 数、叶深度、root/len/height、全树条目数及无共享 owning node。
- 覆盖插入 split 的边界位置与多层 root growth；删除覆盖左右借位、左右合并、连续 underflow 修复和 root collapse。范围、双端交错、完整迭代和可变迭代验证不漏项、不重复且不产生别名。
- 验证重复 key 的保留/返还规则、Set 的 `()` value 路径，以及 `Borrow<Q>` 查询和 range 边界语义。

### 资源失败、panic 与所有权

- 在每个插入预留点注入失败，检查输入返还、树结构与 allocator live blocks；删除必须不分配。Clone 的分配失败和 `Clone` panic 均须清理部分目标并保持源树不变。
- 注入 `Ord` panic，确认比较阶段尚未提交结构修改；注入 key/value 析构 panic，确认容器状态有效，已处理值最多析构一次且不 double-free。
- 覆盖非 `Copy` 值恰好析构一次、带 `Drop` 的 ZST、超对齐 key/value、边界容量/高度，以及 Map/Set `Send`/`Sync` 正负 bounds。

### Unsafe、依赖与性能

- 对 raw-pointer、初始化状态、固定深度栈和 unwind 路径执行 Miri 与独立 unsafe review；检查单独 package 构建、无堆链接和生产依赖闭包，确认不引入 `alloc`、`std` 或全局 allocator。
- 运行 `scripts/bench-tree.py --tree btree --working-set full --part all`，baseline 与 candidate 共用冻结 item plan；每个 family 的标准树与 allocx 树 requested bytes 均须达到目标 LLC 的 `4×`。small、partial、自定义 item 数或 diagnostics-enabled 运行不产生正式 gate。
- 正式计时关闭 diagnostics。139 项分别报告 `allocx / std` 配对 95% bootstrap 区间；上界 `≤ 1.05` 为 pass，下界 `> 1.05` 为 fail，其余为 unresolved。只有 full/all 中 139 项全部 pass 才通过性能 gate；内存请求量与 profile 同时记录，aggregate 平均值不能覆盖单项结果。
- B-tree 结构 profile 和 PMU 计数须独立于正式计时运行。PMU 不支持的事件标为 `unsupported`；占用率估算与节点遍历得到的精确占用率应分开命名。

## 3. 已验证不应重试的方案

## 4. 尚未解决的边界

- 2026-12-12 的当前 runner 记录为 small 工作集，gate 是 `not-applicable`；其中各 family 的树请求字节只有 LLC 的约 `0.006×–0.142×`。当前正式 full/all、超 LLC 验收仍未完成，不能把该记录当作性能通过结论。
- [集合性能重构计划](collections-performance.md) 记录的较早 `t=8` 大于 LLC 运行中有多项 workload 超过 `1.05`；该历史 workload 矩阵不等价于当前 139 项 runner，仍需以当前 full/all 结果逐项确认。
- RFC 0003 §6.3.1 已覆盖 Entry、可变范围和持有型迭代器。暂不定义 `try_extend`、`append`、`split_off` 和排序批量建树；增加这些接口前须单独定义资源失败、输入恢复和 panic 语义。
- 生产 fanout 固定为 `t = 8`，没有可配置 fanout API。benchmark-only 候选不能直接改变生产配置或 RFC 决策。
- 析构 panic 时允许泄漏尚未处理的 payload；契约要求的是结构有效且不 double-drop/double-free，并不保证所有析构都完成。

## 5. B-tree 性能运行记录

本次记录日期：2026-12-14。树 `btree`，模式 `small`，group `all`，LLC 33,554,432 bytes，seed `0x4a6f792120261209`，CPU affinity `0`。运行方式：six interleaved baseline/candidate rounds。CPU `AMD Ryzen 9 7950X 16-Core Processor`；Rust `1.100.1`；Cargo `cargo 1.100.1 (3acc79c0c 2026-11-05)`；target `x86_64-unknown-linux-gnu`；kernel `Linux 7.3.8-xanmod1`；allocator `System; allocx reports Release default helper and prefix-only System.realloc override with helper fallback for other ranges; std same-capability growth uses GlobalAlloc allocate/copy/deallocate; std native reference uses System.realloc`；optimization `profile=bench;opt-level=3 (Cargo default);debug-assertions=false (Cargo default);codegen-units=default;lto=false (Cargo default);RUSTFLAGS=unset`。所选 allocx tree workload 与标准库逐项配对；正式 timing diagnostics 为 `disabled`。

本次记录 `not-applicable`。small 工作集的 gate 固定为 `not-applicable`。full 工作集的性能条件为 `not-applicable`；整体验收为 `not-applicable`，因为空间成本与独立安全验收不由本 driver 判定。单组运行与 small 运行不产生 gate 结论。

Candidate source fingerprint `1e20af16d888346182d84562486e019f9bf2b82ba15d2a55149afb31ac1bd997`；baseline source fingerprint `1e20af16d888346182d84562486e019f9bf2b82ba15d2a55149afb31ac1bd997`；benchmark fingerprint `7301fa12351ad86e24ce96875c5b2135741a6204099216c8a8f0c43b50dc639f`；measurement fingerprint `4a7fd31bb6833fd444d1ca5c21febccf14b697558a5c146f4ae7a06880cf5248`。基线提交：`7d8b39268d15b361472dd74966b40af1d09f6a41`。原始日志、预检 profile、冻结 workload plan 和 JSON 摘要保存在 `/tmp/allocx-tree-20261214T142725Z`。

### 工作集 profile

| Family | Items | std tree bytes | B-tree requested bytes | Input buffer estimate | Tree bytes / LLC (std, allocx) |
| --- | ---: | ---: | ---: | ---: | ---: |
| costly-ord-map | 33,911 | 1,283,544 | 2,711,360 | 3,119,812 | 0.038×, 0.081× |
| layout-map-k32-v32 | 33,911 | 2,246,064 | 4,764,368 | 9,766,368 | 0.067×, 0.142× |
| layout-map-k32-v4 | 33,911 | 1,283,544 | 2,750,096 | 2,237,556 | 0.038×, 0.082× |
| layout-map-k4-v32 | 33,911 | 1,283,544 | 2,711,360 | 1,778,804 | 0.038×, 0.081× |
| layout-map-k4-v4 | 33,911 | 345,704 | 680,136 | 771,952 | 0.010×, 0.020× |
| layout-set-k32 | 33,911 | 1,160,144 | 2,440,208 | 2,093,720 | 0.035×, 0.073× |
| layout-set-k4 | 33,911 | 197,624 | 387,200 | 628,116 | 0.006×, 0.012× |
| standard-map | 33,911 | 345,704 | 680,136 | 678,220 | 0.010×, 0.020× |
| standard-set | 33,911 | 197,624 | 387,200 | 678,220 | 0.006×, 0.012× |

### 逐 workload 计时结果

| Group | Workload | Samples | std median (ns) | std MAD (ns) | B-tree median (ns) | allocx MAD (ns) | allocx / std | 95% paired interval | Performance condition | Baseline allocx / std | Candidate / baseline interval |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- | ---: | ---: |
| standard | `btree-api/map/clear/33911` | 30 | 229773.500 | 1639.500 | 45500.500 | 1324.500 | 0.194648 | 0.193461–0.198010 | not-applicable | 0.202766 | 0.975373 (0.952734–1.114806) |
| standard | `btree-api/map/clone/33911` | 30 | 55496.000 | 950.000 | 57841.000 | 1390.000 | 1.038525 | 1.033660–1.044324 | not-applicable | 1.029494 | 1.029206 (1.013574–1.261774) |
| standard | `btree-api/map/get-mut/33911` | 30 | 686501.000 | 11555.000 | 582324.500 | 5015.500 | 0.855955 | 0.848555–0.858252 | not-applicable | 0.853776 | 1.007742 (0.998913–1.124159) |
| standard | `btree-api/map/iterate-interleaved-ends/33911` | 30 | 32490.500 | 180.000 | 41846.000 | 419.500 | 1.292923 | 1.290012–1.294905 | not-applicable | 1.297047 | 1.247628 (1.063427–1.253266) |
| standard | `btree-api/map/iterate-nth-back/33911` | 30 | 23338.250 | 22.750 | 5442.500 | 272.500 | 0.243046 | 0.235580–0.244758 | not-applicable | 0.237672 | 1.205817 (1.127131–1.256536) |
| standard | `btree-api/map/iterate-nth/33911` | 30 | 12702.750 | 115.000 | 5897.500 | 280.250 | 0.479706 | 0.462180–0.486040 | not-applicable | 0.465576 | 1.186578 (1.107968–1.223689) |
| standard | `btree-api/map/iterate/33911` | 30 | 25535.000 | 145.500 | 38286.000 | 280.000 | 1.501757 | 1.493806–1.507293 | not-applicable | 1.506912 | 1.244882 (1.110332–1.251117) |
| standard | `btree-api/map/pop-first/33911` | 30 | 513918.500 | 7800.000 | 361350.500 | 10634.500 | 0.697725 | 0.689810–0.701263 | not-applicable | 0.691667 | 1.012374 (0.988560–1.101338) |
| standard | `btree-api/map/pop-last/33911` | 30 | 536229.000 | 9020.000 | 300280.000 | 4880.000 | 0.560614 | 0.557733–0.561961 | not-applicable | 0.555169 | 0.999296 (0.995140–1.119973) |
| standard | `btree-api/map/range-hit/33911` | 30 | 15615.500 | 100.500 | 13665.500 | 220.000 | 0.868421 | 0.863844–0.871604 | not-applicable | 0.862226 | 1.019242 (1.001483–1.151375) |
| standard | `btree-api/map/range-miss/33911` | 30 | 43.352 | 3.173 | 69.822 | 3.695 | 1.527551 | 1.414471–1.575582 | not-applicable | 1.482668 | 1.063925 (1.034238–1.166636) |
| standard | `btree-api/map/range-nth-back/33911` | 30 | 6850.125 | 40.125 | 2552.500 | 51.250 | 0.368000 | 0.365991–0.371416 | not-applicable | 0.370797 | 1.003392 (0.990621–1.033582) |
| standard | `btree-api/map/range-nth/33911` | 30 | 7833.875 | 35.000 | 2602.500 | 55.000 | 0.330698 | 0.328826–0.332552 | not-applicable | 0.328045 | 1.013114 (1.000049–1.146560) |
| standard | `btree-api/set/iterate-interleaved-ends/33911` | 30 | 33420.500 | 155.000 | 28460.000 | 189.500 | 0.848836 | 0.846805–0.850465 | not-applicable | 0.854291 | 0.999491 (0.995272–1.084493) |
| standard | `btree-api/set/iterate-nth-back/33911` | 30 | 17757.000 | 115.000 | 4045.000 | 209.833 | 0.228097 | 0.224670–0.229166 | not-applicable | 0.213509 | 1.072981 (0.960056–1.221197) |
| standard | `btree-api/set/iterate-nth/33911` | 30 | 15016.666 | 149.666 | 4890.000 | 318.333 | 0.323580 | 0.309409–0.325882 | not-applicable | 0.308364 | 1.058590 (0.991345–1.199040) |
| standard | `btree-api/set/iterate/33911` | 30 | 24420.500 | 195.500 | 29181.000 | 605.500 | 1.180303 | 1.173412–1.186291 | not-applicable | 1.181889 | 1.018337 (1.001037–1.136739) |
| standard | `btree-api/set/pop-first/33911` | 30 | 476188.000 | 14470.000 | 301360.000 | 4765.000 | 0.627295 | 0.619890–0.634485 | not-applicable | 0.617281 | 1.221928 (1.045789–1.247478) |
| standard | `btree-api/set/pop-last/33911` | 30 | 482673.000 | 3445.000 | 278520.000 | 5359.500 | 0.577848 | 0.576637–0.579741 | not-applicable | 0.575573 | 1.226728 (1.141062–1.238124) |
| standard | `btree-api/set/range-hit/33911` | 30 | 12630.000 | 65.000 | 15220.500 | 175.000 | 1.208512 | 1.203393–1.212416 | not-applicable | 1.214243 | 1.239802 (1.116047–1.246253) |
| standard | `btree-api/set/range-miss/33911` | 30 | 34.745 | 5.000 | 71.441 | 11.949 | 2.090705 | 2.029484–2.132899 | not-applicable | 1.794764 | 1.256911 (1.067226–1.386229) |
| standard | `btree-api/set/range-nth-back/33911` | 30 | 10668.750 | 23.750 | 2782.500 | 38.875 | 0.262776 | 0.261299–0.264422 | not-applicable | 0.262042 | 1.252818 (1.020711–1.264740) |
| standard | `btree-api/set/range-nth/33911` | 30 | 7721.375 | 57.375 | 2961.250 | 55.583 | 0.384423 | 0.383512–0.385634 | not-applicable | 0.382492 | 1.253402 (1.116458–1.262561) |
| standard | `btree-set/working-set/insert/ascending/33911` | 30 | 945780.000 | 13504.500 | 816629.000 | 7810.500 | 0.864135 | 0.861940–0.870031 | not-applicable | 0.864470 | 1.000869 (0.996897–1.129151) |
| standard | `btree-set/working-set/insert/random/33911` | 30 | 1658287.000 | 18280.000 | 2231867.000 | 24495.500 | 1.337697 | 1.330889–1.347438 | not-applicable | 1.343093 | 1.007791 (1.003469–1.139293) |
| standard | `btree-set/working-set/insert/reverse/33911` | 30 | 589115.000 | 15550.500 | 601890.000 | 8615.000 | 1.029323 | 1.022921–1.039006 | not-applicable | 1.044470 | 1.005131 (0.991594–1.109150) |
| standard | `btree-set/working-set/lookup-hit/random/items-33911/queries-4096` | 30 | 161323.000 | 6030.000 | 123687.000 | 16605.000 | 0.709443 | 0.649217–0.789450 | not-applicable | 0.748529 | 0.977093 (0.971031–1.157552) |
| standard | `btree-set/working-set/lookup-hit/sequential/items-33911/queries-4096` | 30 | 116612.000 | 3875.000 | 82212.000 | 4260.500 | 0.699319 | 0.677745–0.721554 | not-applicable | 0.704711 | 0.989954 (0.987469–1.108118) |
| standard | `btree-set/working-set/lookup-hit/skewed-hot/items-33911/queries-4096` | 30 | 95386.500 | 7745.000 | 102822.000 | 11894.500 | 1.022160 | 0.997356–1.080282 | not-applicable | 1.048839 | 1.001548 (0.996041–1.133512) |
| standard | `btree-set/working-set/lookup-miss/sequential/items-33911/queries-4096` | 30 | 117096.500 | 4234.500 | 81421.500 | 1684.500 | 0.702725 | 0.698514–0.712333 | not-applicable | 0.696271 | 1.009907 (1.004661–1.167894) |
| standard | `btree-set/working-set/remove-random/33911` | 30 | 1603726.000 | 18219.500 | 2328878.000 | 14120.000 | 1.455694 | 1.449937–1.458913 | not-applicable | 1.456475 | 0.998760 (0.995069–1.131052) |
| standard | `btree-set/working-set/remove-sequential/33911` | 30 | 401976.500 | 12815.500 | 557444.000 | 29190.000 | 1.343004 | 1.314143–1.351091 | not-applicable | 1.326767 | 1.024241 (1.005842–1.128394) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/insert-ascending/33911` | 30 | 6532793.000 | 33635.500 | 2994179.000 | 14586.000 | 0.457903 | 0.457372–0.459073 | not-applicable | 0.458835 | 1.000612 (0.998289–1.140464) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/insert-random/33911` | 30 | 4871576.000 | 22470.500 | 3939414.000 | 19175.000 | 0.808503 | 0.806822–0.809694 | not-applicable | 0.809547 | 0.998765 (0.995157–1.139957) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/random/insert-ascending/items-33911/queries-4096` | 30 | 565539.500 | 11650.500 | 355321.000 | 14610.500 | 0.628093 | 0.611961–0.640775 | not-applicable | 0.619006 | 1.004418 (0.998776–1.160827) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/random/insert-random/items-33911/queries-4096` | 30 | 568430.000 | 11185.000 | 364721.000 | 15385.000 | 0.634574 | 0.622154–0.650303 | not-applicable | 0.635310 | 1.001228 (0.996028–1.141822) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/sequential/insert-ascending/items-33911/queries-4096` | 30 | 526079.000 | 12020.500 | 336986.000 | 16416.000 | 0.630018 | 0.622301–0.645225 | not-applicable | 0.624781 | 1.002258 (0.995966–1.162030) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/sequential/insert-random/items-33911/queries-4096` | 30 | 527978.500 | 9210.000 | 345270.500 | 16235.000 | 0.645336 | 0.631729–0.662618 | not-applicable | 0.639112 | 1.001774 (0.994053–1.146026) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/skewed-hot/insert-ascending/items-33911/queries-4096` | 30 | 333000.500 | 12550.000 | 312275.500 | 1035.500 | 0.954033 | 0.940041–0.963731 | not-applicable | 0.954110 | 1.001364 (1.000450–1.183040) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/skewed-hot/insert-random/items-33911/queries-4096` | 30 | 343035.500 | 10305.000 | 339656.000 | 2785.500 | 1.006726 | 1.000132–1.013581 | not-applicable | 1.010249 | 1.000177 (0.998004–1.138965) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-miss/ascending/items-33911/queries-4096` | 30 | 547969.500 | 14831.000 | 360641.000 | 17740.500 | 0.652723 | 0.638347–0.662365 | not-applicable | 0.653599 | 0.999834 (0.997234–1.124459) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-miss/random/items-33911/queries-4096` | 30 | 545189.000 | 9075.000 | 365936.000 | 16795.000 | 0.658591 | 0.649146–0.678725 | not-applicable | 0.655176 | 0.997730 (0.995732–1.141536) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/remove-random/insert-ascending/33911` | 30 | 4883980.500 | 24640.000 | 4004885.500 | 15324.500 | 0.822131 | 0.820697–0.823201 | not-applicable | 0.820157 | 1.003111 (1.000264–1.142612) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/remove-random/insert-random/33911` | 30 | 4878670.500 | 19160.500 | 3901334.500 | 31666.000 | 0.797471 | 0.796064–0.799475 | not-applicable | 0.796754 | 1.005366 (0.997762–1.140051) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/remove-sequential/insert-ascending/33911` | 30 | 1591271.000 | 49865.500 | 3494957.000 | 29670.000 | 2.222478 | 2.197499–2.249845 | not-applicable | 2.216657 | 1.011489 (1.003663–1.139511) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/remove-sequential/insert-random/33911` | 30 | 4895000.500 | 25760.000 | 3864068.500 | 19791.500 | 0.790539 | 0.789345–0.791498 | not-applicable | 0.788525 | 1.004531 (0.999436–1.139797) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/insert/random` | 30 | 23405.500 | 2095.000 | 28760.500 | 4020.500 | 1.158720 | 1.109003–1.277799 | not-applicable | 1.163604 | 1.002467 (0.980739–1.245965) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/random/contains-key` | 30 | 163018.000 | 10590.500 | 177858.000 | 15860.000 | 1.042259 | 0.986959–1.153011 | not-applicable | 1.046108 | 0.998745 (0.995259–1.166782) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/random/get` | 30 | 156432.000 | 5829.500 | 177427.500 | 20600.000 | 1.004689 | 0.987397–1.130471 | not-applicable | 0.997218 | 1.005902 (1.003355–1.157810) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/random/get-value` | 30 | 166682.500 | 9810.000 | 195713.000 | 19095.500 | 1.127894 | 1.096527–1.209052 | not-applicable | 1.118099 | 1.018122 (1.009691–1.158082) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/sequential/contains-key` | 30 | 101426.500 | 9820.500 | 126222.000 | 13425.000 | 1.240735 | 1.206423–1.270737 | not-applicable | 1.211683 | 1.085157 (1.005199–1.259000) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/sequential/get` | 30 | 100616.500 | 6215.000 | 115742.000 | 3835.000 | 1.177964 | 1.156681–1.197453 | not-applicable | 1.172083 | 1.002744 (0.993140–1.146788) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/sequential/get-value` | 30 | 99851.500 | 4545.000 | 126737.000 | 2535.000 | 1.271273 | 1.253545–1.290618 | not-applicable | 1.293366 | 0.997146 (0.990861–1.242392) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/skewed-hot/contains-key` | 30 | 77996.000 | 7465.000 | 122612.000 | 13900.500 | 1.517616 | 1.470983–1.594435 | not-applicable | 1.509250 | 1.007727 (0.996067–1.156035) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/skewed-hot/get` | 30 | 83791.000 | 9489.500 | 121972.000 | 14305.000 | 1.448177 | 1.406503–1.593813 | not-applicable | 1.417264 | 1.005441 (0.998479–1.131140) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/skewed-hot/get-value` | 30 | 82346.000 | 6125.000 | 132482.500 | 15650.500 | 1.518892 | 1.460166–1.667844 | not-applicable | 1.596913 | 1.007944 (1.001149–1.082232) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-miss/random/contains-key` | 30 | 180538.000 | 8695.000 | 142382.000 | 10695.000 | 0.775659 | 0.760971–0.812639 | not-applicable | 0.774797 | 1.015557 (0.994846–1.169726) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-miss/random/get` | 30 | 184143.000 | 13265.500 | 141407.500 | 8580.500 | 0.771347 | 0.758696–0.791518 | not-applicable | 0.779594 | 1.013863 (0.991949–1.125348) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/remove/random` | 30 | 32110.000 | 2860.000 | 37100.500 | 8389.500 | 1.278148 | 0.961969–1.358949 | not-applicable | 1.273403 | 1.023183 (0.971503–1.257377) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/update/random` | 30 | 57011.000 | 4640.000 | 75181.500 | 8204.500 | 1.359951 | 1.185652–1.500145 | not-applicable | 1.292032 | 1.001911 (0.984821–1.211508) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/insert/random` | 30 | 22840.500 | 2599.500 | 26235.500 | 3280.500 | 1.131776 | 1.029647–1.194823 | not-applicable | 1.135163 | 0.996381 (0.986134–1.200625) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/random/contains-key` | 30 | 172048.000 | 14740.500 | 176578.000 | 18255.000 | 1.018601 | 0.969983–1.050231 | not-applicable | 0.982589 | 1.009081 (1.004781–1.179383) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/random/get` | 30 | 155562.500 | 8455.000 | 175028.000 | 22415.500 | 1.034737 | 1.000573–1.163686 | not-applicable | 1.055722 | 1.009168 (1.001747–1.109586) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/random/get-value` | 30 | 170708.000 | 13515.500 | 182388.000 | 21920.500 | 1.043545 | 1.028514–1.072739 | not-applicable | 1.046391 | 0.993367 (0.988866–1.161831) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/sequential/contains-key` | 30 | 108162.000 | 8205.500 | 113601.500 | 3964.500 | 1.069975 | 1.050285–1.078818 | not-applicable | 1.094475 | 1.016704 (1.000444–1.156774) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/sequential/get` | 30 | 96552.000 | 4625.000 | 111167.000 | 3325.500 | 1.177031 | 1.163853–1.191596 | not-applicable | 1.195934 | 1.007930 (0.996588–1.128116) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/sequential/get-value` | 30 | 106711.500 | 5790.000 | 107267.000 | 2705.000 | 1.010557 | 1.002196–1.029115 | not-applicable | 1.041658 | 1.006075 (0.995774–1.114374) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/skewed-hot/contains-key` | 30 | 82461.500 | 8835.500 | 122752.000 | 14940.500 | 1.443086 | 1.384114–1.534279 | not-applicable | 1.466374 | 0.988783 (0.975160–1.127944) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/skewed-hot/get` | 30 | 81956.500 | 9330.500 | 122747.000 | 14745.500 | 1.507568 | 1.450871–1.621094 | not-applicable | 1.497869 | 0.979660 (0.975852–1.187584) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/skewed-hot/get-value` | 30 | 78211.500 | 5895.000 | 125762.000 | 15126.000 | 1.501568 | 1.458925–1.619288 | not-applicable | 1.586040 | 1.000227 (0.961644–1.070969) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-miss/random/contains-key` | 30 | 178838.000 | 9950.000 | 137432.500 | 6265.500 | 0.762696 | 0.750988–0.801567 | not-applicable | 0.771936 | 0.997880 (0.991941–1.138618) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-miss/random/get` | 30 | 172693.000 | 9855.500 | 137307.500 | 6305.500 | 0.789387 | 0.783857–0.817227 | not-applicable | 0.790619 | 1.004617 (0.999537–1.110891) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/remove/random` | 30 | 29050.000 | 2950.000 | 38091.000 | 6415.500 | 1.345881 | 1.109449–1.434624 | not-applicable | 1.335534 | 1.018892 (0.987458–1.145565) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/update/random` | 30 | 57966.000 | 6405.500 | 74171.000 | 8330.000 | 1.219396 | 1.144367–1.409119 | not-applicable | 1.304429 | 1.006246 (0.998506–1.073956) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/insert/random` | 30 | 22025.500 | 2335.000 | 26680.500 | 2710.500 | 1.193903 | 1.184946–1.206685 | not-applicable | 1.179694 | 1.031924 (1.005237–1.152839) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/random/contains-key` | 30 | 149637.500 | 13890.000 | 129402.000 | 19715.000 | 0.777743 | 0.748923–0.930949 | not-applicable | 0.768465 | 1.013041 (1.001530–1.121758) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/random/get` | 30 | 148762.000 | 8175.000 | 129537.000 | 22800.000 | 0.766920 | 0.734105–0.897092 | not-applicable | 0.764982 | 1.006966 (1.001267–1.149728) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/random/get-value` | 30 | 157668.000 | 15406.000 | 148187.500 | 16945.500 | 0.804689 | 0.790287–0.980065 | not-applicable | 0.811772 | 1.006200 (0.995839–1.140055) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/sequential/contains-key` | 30 | 109132.000 | 10680.500 | 89966.500 | 10590.000 | 0.797488 | 0.766125–0.844830 | not-applicable | 0.814934 | 1.006297 (1.000119–1.139495) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/sequential/get` | 30 | 107712.000 | 10190.500 | 91321.500 | 8695.000 | 0.786660 | 0.761496–0.872282 | not-applicable | 0.788177 | 1.012643 (1.000057–1.231447) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/sequential/get-value` | 30 | 109982.000 | 9940.500 | 101596.500 | 3335.000 | 0.939320 | 0.926415–0.981645 | not-applicable | 0.946198 | 1.008231 (1.001327–1.159268) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/skewed-hot/contains-key` | 30 | 57971.000 | 12175.000 | 101821.500 | 11619.500 | 1.731696 | 1.512638–1.971027 | not-applicable | 1.682588 | 1.007016 (0.996017–1.137693) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/skewed-hot/get` | 30 | 65241.000 | 10570.500 | 102716.500 | 11415.500 | 1.637008 | 1.514816–1.787277 | not-applicable | 1.616678 | 1.015953 (1.003591–1.157485) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/skewed-hot/get-value` | 30 | 58031.000 | 11030.000 | 108682.000 | 10595.500 | 1.867817 | 1.631812–2.089898 | not-applicable | 1.709309 | 1.004861 (1.001228–1.111781) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-miss/random/contains-key` | 30 | 148587.500 | 9410.500 | 94691.000 | 6054.500 | 0.612353 | 0.597847–0.651974 | not-applicable | 0.625231 | 1.001142 (0.998139–1.120942) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-miss/random/get` | 30 | 157572.500 | 10750.500 | 94566.500 | 6224.500 | 0.610618 | 0.578359–0.633635 | not-applicable | 0.592482 | 0.999066 (0.990647–1.163772) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/remove/random` | 30 | 30910.500 | 3419.500 | 37405.500 | 5175.000 | 1.205377 | 1.102356–1.272043 | not-applicable | 1.215453 | 1.014569 (1.001368–1.143673) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/update/random` | 30 | 50605.500 | 7444.500 | 64591.000 | 6555.000 | 1.201730 | 1.167356–1.575438 | not-applicable | 1.237667 | 0.999701 (0.995702–1.027104) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/insert/random` | 30 | 21205.500 | 2420.000 | 25955.000 | 2835.000 | 1.205022 | 1.195229–1.228878 | not-applicable | 1.196579 | 1.016230 (1.001213–1.220083) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/random/contains-key` | 30 | 137822.000 | 8640.000 | 123932.000 | 13350.000 | 0.795433 | 0.784103–0.918015 | not-applicable | 0.788134 | 1.009268 (0.997849–1.143087) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/random/get` | 30 | 143777.000 | 11950.000 | 123992.000 | 8205.000 | 0.779109 | 0.759569–0.897155 | not-applicable | 0.771062 | 1.014202 (1.007200–1.125098) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/random/get-value` | 30 | 140382.000 | 9155.000 | 126952.500 | 14221.000 | 0.798551 | 0.781613–0.941236 | not-applicable | 0.804605 | 1.010791 (1.001106–1.139289) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/sequential/contains-key` | 30 | 100781.500 | 10505.500 | 79951.500 | 4890.500 | 0.821578 | 0.798870–0.850923 | not-applicable | 0.821035 | 1.004911 (0.994334–1.171791) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/sequential/get` | 30 | 101491.500 | 9750.000 | 78532.000 | 4166.000 | 0.803201 | 0.777555–0.829985 | not-applicable | 0.797883 | 1.003482 (0.996684–1.163755) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/sequential/get-value` | 30 | 100902.000 | 10546.000 | 78936.500 | 3825.000 | 0.809008 | 0.786909–0.828738 | not-applicable | 0.806588 | 1.004570 (0.995286–1.144846) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/skewed-hot/contains-key` | 30 | 56890.500 | 10790.000 | 101637.000 | 12160.500 | 1.821245 | 1.542439–1.961161 | not-applicable | 1.770708 | 1.003552 (1.001487–1.148161) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/skewed-hot/get` | 30 | 61911.000 | 12630.000 | 101041.000 | 12170.500 | 1.675005 | 1.525188–1.806996 | not-applicable | 1.621531 | 1.001599 (0.998089–1.155371) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/skewed-hot/get-value` | 30 | 62431.000 | 11920.000 | 102116.500 | 12080.000 | 1.638086 | 1.507362–1.820710 | not-applicable | 1.668156 | 1.004224 (0.999951–1.143164) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-miss/random/contains-key` | 30 | 141992.000 | 11350.000 | 90897.000 | 4520.500 | 0.640093 | 0.628366–0.658045 | not-applicable | 0.634785 | 1.017272 (1.006871–1.146888) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-miss/random/get` | 30 | 144442.500 | 10260.500 | 89281.000 | 3279.000 | 0.621888 | 0.609541–0.637926 | not-applicable | 0.622014 | 1.017120 (0.992244–1.053238) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/remove/random` | 30 | 26245.500 | 2835.000 | 34135.500 | 4380.500 | 1.262953 | 1.249972–1.277258 | not-applicable | 1.252719 | 1.004486 (0.997049–1.139210) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/update/random` | 30 | 50541.000 | 2375.000 | 62271.000 | 3025.000 | 1.248024 | 1.218707–1.259482 | not-applicable | 1.253692 | 0.999049 (0.994217–1.142871) |
| layout | `btree/layout/set/key-32-bytes/working-set/33911/insert/random` | 30 | 16755.000 | 2920.000 | 23951.000 | 4089.500 | 1.368220 | 1.353849–1.445003 | not-applicable | 1.413589 | 0.993673 (0.919146–1.126981) |
| layout | `btree/layout/set/key-32-bytes/working-set/33911/lookup-hit/random` | 30 | 156707.500 | 7645.500 | 172793.000 | 18700.000 | 1.028596 | 0.987040–1.138316 | not-applicable | 1.029167 | 0.994726 (0.991210–1.094093) |
| layout | `btree/layout/set/key-32-bytes/working-set/33911/lookup-hit/sequential` | 30 | 100956.500 | 5355.500 | 111112.000 | 3740.000 | 1.116395 | 1.102019–1.121941 | not-applicable | 1.108665 | 1.020525 (0.998376–1.121160) |
| layout | `btree/layout/set/key-32-bytes/working-set/33911/lookup-hit/skewed-hot` | 30 | 79611.000 | 6070.000 | 122197.000 | 14605.000 | 1.446310 | 1.415535–1.549370 | not-applicable | 1.452527 | 1.002470 (0.996228–1.124190) |
| layout | `btree/layout/set/key-32-bytes/working-set/33911/lookup-miss/random` | 30 | 183953.000 | 9495.500 | 138327.000 | 7200.000 | 0.749283 | 0.740657–0.770053 | not-applicable | 0.746163 | 1.004249 (0.999069–1.168801) |
| layout | `btree/layout/set/key-32-bytes/working-set/33911/remove/random` | 30 | 27300.000 | 3360.000 | 30445.500 | 8055.500 | 1.224918 | 0.950815–1.343676 | not-applicable | 1.218299 | 1.006777 (0.984804–1.092758) |
| layout | `btree/layout/set/key-32-bytes/working-set/33911/update/random` | 30 | 47751.000 | 5495.500 | 66456.000 | 8670.500 | 1.344528 | 1.174151–1.549084 | not-applicable | 1.286014 | 0.999883 (0.993621–1.185668) |
| layout | `btree/layout/set/key-4-bytes/working-set/33911/insert/random` | 30 | 20085.500 | 2685.500 | 23545.000 | 2614.500 | 1.172233 | 1.155547–1.181559 | not-applicable | 1.177049 | 1.001166 (0.994699–1.082963) |
| layout | `btree/layout/set/key-4-bytes/working-set/33911/lookup-hit/random` | 30 | 160282.500 | 4915.000 | 121122.000 | 19010.500 | 0.740391 | 0.651829–0.766539 | not-applicable | 0.754418 | 1.003648 (0.994423–1.040159) |
| layout | `btree/layout/set/key-4-bytes/working-set/33911/lookup-hit/sequential` | 30 | 115717.000 | 3020.000 | 77251.000 | 3725.000 | 0.663451 | 0.645825–0.677405 | not-applicable | 0.680866 | 1.008599 (1.002876–1.126688) |
| layout | `btree/layout/set/key-4-bytes/working-set/33911/lookup-hit/skewed-hot` | 30 | 94876.500 | 7270.000 | 102476.000 | 12300.000 | 1.030030 | 0.996628–1.114253 | not-applicable | 1.099691 | 1.000961 (0.990776–1.041049) |
| layout | `btree/layout/set/key-4-bytes/working-set/33911/lookup-miss/random` | 30 | 161638.000 | 4335.000 | 85496.500 | 1935.000 | 0.530943 | 0.525547–0.536033 | not-applicable | 0.530486 | 1.002239 (0.989611–1.166085) |
| layout | `btree/layout/set/key-4-bytes/working-set/33911/remove/random` | 30 | 24695.500 | 2184.500 | 19205.500 | 4350.000 | 0.869184 | 0.620784–0.893749 | not-applicable | 1.032480 | 0.985600 (0.911679–1.025354) |
| layout | `btree/layout/set/key-4-bytes/working-set/33911/update/random` | 30 | 46590.500 | 1264.500 | 59081.000 | 3120.000 | 1.233306 | 1.228458–1.241098 | not-applicable | 1.241427 | 1.000632 (0.995532–1.172005) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/insert-ascending/33911` | 30 | 1137373.500 | 55116.000 | 1135964.000 | 8235.500 | 1.019953 | 1.011913–1.027757 | not-applicable | 1.016840 | 1.005239 (1.000079–1.126829) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/insert-random/33911` | 30 | 2065448.500 | 19289.500 | 2944748.500 | 24765.000 | 1.427010 | 1.420835–1.433909 | not-applicable | 1.424570 | 1.005627 (0.997383–1.137729) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/random/insert-ascending/items-33911/queries-4096` | 30 | 180963.000 | 5765.500 | 181793.000 | 22590.000 | 0.973929 | 0.902861–1.015226 | not-applicable | 0.957479 | 1.006958 (1.004622–1.128443) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/random/insert-random/items-33911/queries-4096` | 30 | 179023.000 | 5915.000 | 210443.500 | 28265.500 | 1.128596 | 1.029484–1.192970 | not-applicable | 1.123060 | 0.994591 (0.987762–1.130676) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/sequential/insert-ascending/items-33911/queries-4096` | 30 | 109802.000 | 7170.000 | 117447.000 | 4605.000 | 1.097693 | 1.066879–1.117570 | not-applicable | 1.090203 | 0.999716 (0.991473–1.132383) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/sequential/insert-random/items-33911/queries-4096` | 30 | 107087.000 | 3949.500 | 162632.500 | 19265.500 | 1.496854 | 1.308611–1.558401 | not-applicable | 1.420723 | 0.987848 (0.982550–1.041012) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/skewed-hot/insert-ascending/items-33911/queries-4096` | 30 | 92076.500 | 5065.500 | 122952.000 | 14375.000 | 1.259434 | 1.219838–1.359433 | not-applicable | 1.286746 | 1.001604 (0.995106–1.120273) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/skewed-hot/insert-random/items-33911/queries-4096` | 30 | 92992.000 | 5050.500 | 147627.500 | 15835.500 | 1.506322 | 1.455951–1.629372 | not-applicable | 1.516678 | 1.007244 (1.002623–1.129178) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-miss/ascending/items-33911/queries-4096` | 30 | 127172.000 | 8515.000 | 112252.000 | 515.000 | 0.933007 | 0.915653–0.940151 | not-applicable | 0.949793 | 1.003494 (1.000135–1.155119) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-miss/random/items-33911/queries-4096` | 30 | 122242.000 | 4410.000 | 147223.000 | 15665.500 | 1.204889 | 1.109122–1.237620 | not-applicable | 1.129769 | 0.991198 (0.987901–1.166883) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/remove-random/insert-ascending/33911` | 30 | 1979397.500 | 14610.500 | 3267063.500 | 23726.000 | 1.644446 | 1.640977–1.656940 | not-applicable | 1.651905 | 1.005903 (1.003674–1.125233) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/remove-random/insert-random/33911` | 30 | 1999758.000 | 14800.000 | 3095110.500 | 25385.000 | 1.550889 | 1.549623–1.555501 | not-applicable | 1.557967 | 1.003333 (1.000138–1.127653) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/remove-sequential/insert-ascending/33911` | 30 | 1252496.000 | 45191.500 | 1114403.000 | 15995.000 | 0.917578 | 0.903475–0.941593 | not-applicable | 1.222306 | 0.997880 (0.975031–1.032892) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/remove-sequential/insert-random/33911` | 30 | 2003407.500 | 24625.500 | 3059700.500 | 22735.000 | 1.536679 | 1.530965–1.546374 | not-applicable | 1.554335 | 0.997547 (0.992884–1.128048) |
| standard | `btree/working-set/insert/ascending/33911` | 30 | 1061057.000 | 14085.500 | 875324.000 | 11205.000 | 0.823171 | 0.820127–0.831105 | not-applicable | 0.823014 | 0.999504 (0.995643–1.136111) |
| standard | `btree/working-set/insert/random/33911` | 30 | 1803495.000 | 21721.000 | 2384429.500 | 29195.500 | 1.319903 | 1.314626–1.324629 | not-applicable | 1.316651 | 1.006675 (0.997555–1.133120) |
| standard | `btree/working-set/insert/reverse/33911` | 30 | 599995.000 | 18715.500 | 649971.000 | 16855.500 | 1.094721 | 1.080732–1.110214 | not-applicable | 1.095801 | 1.005542 (0.988467–1.097528) |
| standard | `btree/working-set/lookup-hit/random/items-33911/queries-4096` | 30 | 164117.500 | 6830.000 | 128762.000 | 13930.000 | 0.721782 | 0.667380–0.803869 | not-applicable | 0.726064 | 1.008471 (0.993077–1.139530) |
| standard | `btree/working-set/lookup-hit/sequential/items-33911/queries-4096` | 30 | 117062.000 | 2890.000 | 82346.500 | 5675.000 | 0.686469 | 0.665267–0.715753 | not-applicable | 0.677687 | 1.000324 (0.992531–1.148460) |
| standard | `btree/working-set/lookup-hit/skewed-hot/items-33911/queries-4096` | 30 | 94457.000 | 7740.500 | 102586.000 | 11935.000 | 1.057813 | 1.036397–1.111145 | not-applicable | 1.052015 | 1.010907 (1.006200–1.136240) |
| standard | `btree/working-set/lookup-miss/sequential/items-33911/queries-4096` | 30 | 122772.000 | 6505.000 | 80816.000 | 2354.500 | 0.670209 | 0.661252–0.681162 | not-applicable | 0.672460 | 1.005762 (1.004477–1.147591) |
| standard | `btree/working-set/remove-random/33911` | 30 | 2012313.000 | 23576.000 | 2545572.000 | 30291.000 | 1.260664 | 1.256035–1.263628 | not-applicable | 1.254518 | 1.002317 (0.995472–1.141698) |
| standard | `btree/working-set/remove-sequential/33911` | 30 | 481247.500 | 5320.500 | 630945.000 | 16545.500 | 1.296337 | 1.283549–1.316070 | not-applicable | 1.305514 | 0.996103 (0.986251–1.017188) |

复现：`python3 scripts/bench-tree.py --tree btree --baseline-commit 7d8b39268d15b361472dd74966b40af1d09f6a41 --working-set small --part all --seed 0x4a6f792120261209`。

## 6. 验收条件

- [ ] `allocx-btree` 单独构建；生产依赖和 no-alloc 链接检查符合 crate 边界。
- [ ] Map/Set 结构、失败原子性、panic、ZST、超对齐、析构和线程 bounds 覆盖 RFC 0000 §11 与 RFC 0003 §6 的契约。
- [ ] 统一 runner 运行完整 69 standard + 70 layout workload；baseline/candidate 共用冻结 item plan，正式计时 diagnostics 关闭。
- [ ] full/all 中每个 family 达到 `4× LLC` 工作集，139 项逐项报告配对区间，且上界均 `≤ 1.05`。
- [ ] 报告 requested bytes、结构 profile、环境与复现信息；失败和未决 workload 不被聚合统计掩盖。

报告只对其记录的 workload、目标平台、CPU、编译器和 allocator 路径有效；不据单机测量承诺跨平台性能。

## 7. 参考

- [RFC 0000：allocx，§11 经典 B-tree、§16.3–§16.4](../rfcs/RFC-0000-allocx.md)
- [RFC 0003：Collections，§6 BTreeMap/Set、§15.2–§15.3](../rfcs/RFC-0003-collections.md)
- [集合性能重构计划](collections-performance.md)
- [B+ tree crate 实施方案](bplus-tree-crate.md)
- [当前集合诊断基线](../benchmarks/collections-baseline.md)
- [统一 tree benchmark harness](../../crates/allocx/benches/collections.rs)
