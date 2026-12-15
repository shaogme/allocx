# 经典 B-tree crate 实施方案

- **状态：** `allocx-btree`、Map/Set API 和统一 benchmark runner 已实现；已补充[同构造、叶段游标与更新实测](../benchmarks/btree-leaf-runs.md)，正式 full/all 性能验收尚未完成。
- **目标：** 维护独立的 allocator-aware 经典 B-tree crate，提供 `BTreeMap` 与 `BTreeSet`，并以 RFC 契约和逐 workload 验收结果约束后续实现。
- **规范来源：** [RFC 0000 §11、§16.3–§16.4](../rfcs/RFC-0000-allocx.md)、[RFC 0003 §6、§15.2–§15.3](../rfcs/RFC-0003-collections.md)。本计划记录当前实现结构、验证要求和未决事项；规范冲突以 RFC 为准。

## 1. 实施方案

### Crate 边界

`allocx-btree` 是独立的 `no_std` crate，生产依赖只有 `allocx-core`，测试使用 `allocx-testkit`。节点由调用方显式提供并按值持有的 allocator handle 分配、释放；生产代码不依赖 Rust `alloc`、`std`、全局 allocator、B+ crate 或第三方树实现。Facade 的 `btree` feature 继续导出经典 B-tree；独立的 `allocx-bplus` 保持单独命名和 opt-in，不替代该入口。

### 节点与搜索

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

本次记录日期：2026-12-15。树 `btree`，模式 `small`，group `all`，LLC 33,554,432 bytes，seed `0x4a6f792120261209`，CPU affinity `0`。运行方式：six interleaved baseline/candidate rounds。CPU `AMD Ryzen 9 7950X 16-Core Processor`；Rust `1.100.1`；Cargo `cargo 1.100.1 (3acc79c0c 2026-11-05)`；target `x86_64-unknown-linux-gnu`；kernel `Linux 7.3.8-xanmod1`；allocator `System; allocx reports Release default helper and prefix-only System.realloc override with helper fallback for other ranges; std same-capability growth uses GlobalAlloc allocate/copy/deallocate; std native reference uses System.realloc`；optimization `profile=bench;opt-level=3 (Cargo default);debug-assertions=false (Cargo default);codegen-units=default;lto=false (Cargo default);RUSTFLAGS=unset`。所选 allocx tree workload 与标准库逐项配对；正式 timing diagnostics 为 `disabled`。

本次记录 `not-applicable`。small 工作集的 gate 固定为 `not-applicable`。full 工作集的性能条件为 `not-applicable`；整体验收为 `not-applicable`，因为空间成本与独立安全验收不由本 driver 判定。单组运行与 small 运行不产生 gate 结论。

Candidate source fingerprint `95cd5b279d0efaa22f863dffd088ea0fc644440531a3efdc86bc2b492152459e`；baseline source fingerprint `95cd5b279d0efaa22f863dffd088ea0fc644440531a3efdc86bc2b492152459e`；benchmark fingerprint `7301fa12351ad86e24ce96875c5b2135741a6204099216c8a8f0c43b50dc639f`；measurement fingerprint `e8d55fadcf3ae7c6dafe32814cfef1440229f01be25030573953ac6a8402b6bc`。基线提交：`90bea1fa74913f777e91702c3a751087d5fe87bb`。原始日志、预检 profile、冻结 workload plan 和 JSON 摘要保存在 `/tmp/allocx-tree-20261215T033215Z`。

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
| standard | `btree-api/map/clear/33911` | 30 | 230062.000 | 680.000 | 48095.000 | 604.500 | 0.209272 | 0.207702–0.210317 | not-applicable | 0.206614 | 1.000522 (0.986289–1.004811) |
| standard | `btree-api/map/clone/33911` | 30 | 57265.500 | 2300.000 | 55435.500 | 175.000 | 0.969216 | 0.810926–1.003800 | not-applicable | 1.000176 | 1.005054 (1.000814–1.008211) |
| standard | `btree-api/map/get-mut/33911` | 30 | 679601.500 | 5375.500 | 473844.500 | 1735.000 | 0.698904 | 0.695678–0.700079 | not-applicable | 0.697040 | 1.000992 (1.000032–1.003227) |
| standard | `btree-api/map/iterate-interleaved-ends/33911` | 30 | 28515.500 | 95.500 | 37600.000 | 260.500 | 1.317684 | 1.311436–1.322163 | not-applicable | 1.312630 | 1.001049 (0.993485–1.005224) |
| standard | `btree-api/map/iterate-nth-back/33911` | 30 | 12386.666 | 35.000 | 4560.500 | 82.834 | 0.365906 | 0.360592–0.371231 | not-applicable | 0.354717 | 1.038070 (1.008640–1.053187) |
| standard | `btree-api/map/iterate-nth/33911` | 30 | 11111.666 | 65.834 | 4683.000 | 61.334 | 0.419397 | 0.417106–0.421257 | not-applicable | 0.425459 | 0.981554 (0.971240–0.989315) |
| standard | `btree-api/map/iterate/33911` | 30 | 25020.000 | 80.000 | 19260.000 | 180.000 | 0.767866 | 0.764149–0.773495 | not-applicable | 0.754578 | 1.012422 (1.009706–1.022109) |
| standard | `btree-api/map/pop-first/33911` | 30 | 511740.000 | 5385.500 | 361628.500 | 2795.000 | 0.705795 | 0.700576–0.712436 | not-applicable | 0.703804 | 1.005021 (0.992397–1.014681) |
| standard | `btree-api/map/pop-last/33911` | 30 | 509280.000 | 12230.500 | 302307.500 | 3889.500 | 0.602976 | 0.596398–0.739513 | not-applicable | 0.580507 | 1.006204 (1.000432–1.268170) |
| standard | `btree-api/map/range-hit/33911` | 30 | 12900.000 | 70.000 | 13730.000 | 109.500 | 1.062972 | 1.059141–1.070538 | not-applicable | 1.051382 | 1.014394 (1.008182–1.019050) |
| standard | `btree-api/map/range-miss/33911` | 30 | 35.130 | 2.013 | 72.388 | 2.228 | 1.929779 | 1.799679–2.030215 | not-applicable | 1.675345 | 1.140842 (1.116354–1.191800) |
| standard | `btree-api/map/range-nth-back/33911` | 30 | 6865.125 | 26.250 | 2545.000 | 33.875 | 0.368814 | 0.365288–0.373429 | not-applicable | 0.364114 | 1.011445 (1.005005–1.013825) |
| standard | `btree-api/map/range-nth/33911` | 30 | 9641.375 | 27.375 | 2802.500 | 18.750 | 0.290519 | 0.289480–0.292062 | not-applicable | 0.288619 | 1.012158 (1.006723–1.015946) |
| standard | `btree-api/set/iterate-interleaved-ends/33911` | 30 | 22455.500 | 195.000 | 33721.000 | 241.000 | 1.514339 | 1.505491–1.519258 | not-applicable | 1.496077 | 1.004457 (0.999142–1.015228) |
| standard | `btree-api/set/iterate-nth-back/33911` | 30 | 17815.500 | 39.833 | 3950.000 | 120.000 | 0.222009 | 0.218990–0.232075 | not-applicable | 0.215900 | 1.025171 (1.012598–1.059536) |
| standard | `btree-api/set/iterate-nth/33911` | 30 | 10366.834 | 73.500 | 4665.000 | 21.500 | 0.450745 | 0.445030–0.453416 | not-applicable | 0.456732 | 0.989265 (0.974175–1.001113) |
| standard | `btree-api/set/iterate/33911` | 30 | 26445.000 | 80.500 | 16825.500 | 100.500 | 0.631717 | 0.629862–0.637861 | not-applicable | 0.633366 | 0.990867 (0.987649–0.993787) |
| standard | `btree-api/set/pop-first/33911` | 30 | 396854.000 | 4894.500 | 250447.500 | 3514.500 | 0.627536 | 0.621491–0.637558 | not-applicable | 0.625726 | 0.997816 (0.968821–1.008743) |
| standard | `btree-api/set/pop-last/33911` | 30 | 399308.500 | 1894.500 | 226412.000 | 1130.500 | 0.566783 | 0.563998–0.571326 | not-applicable | 0.575163 | 0.993309 (0.985367–0.999184) |
| standard | `btree-api/set/range-hit/33911` | 30 | 9823.500 | 76.833 | 4691.666 | 123.334 | 0.451275 | 0.440038–0.480822 | not-applicable | 0.451748 | 1.044696 (0.974985–1.075552) |
| standard | `btree-api/set/range-miss/33911` | 30 | 30.728 | 2.048 | 66.667 | 3.611 | 2.187376 | 2.128382–2.240117 | not-applicable | 1.854982 | 1.193597 (1.154754–1.203118) |
| standard | `btree-api/set/range-nth-back/33911` | 30 | 9160.000 | 25.000 | 2291.250 | 31.250 | 0.250273 | 0.247981–0.257812 | not-applicable | 0.252163 | 0.997828 (0.969671–1.027345) |
| standard | `btree-api/set/range-nth/33911` | 30 | 7258.750 | 88.750 | 2616.375 | 13.750 | 0.359149 | 0.337569–0.361952 | not-applicable | 0.334024 | 0.997627 (0.990568–1.002864) |
| standard | `btree-set/working-set/insert/ascending/33911` | 30 | 1004534.000 | 52590.000 | 857172.500 | 8820.000 | 0.887256 | 0.833447–0.898001 | not-applicable | 0.832259 | 1.016824 (1.013614–1.023707) |
| standard | `btree-set/working-set/insert/random/33911` | 30 | 1661035.500 | 4805.000 | 2272435.500 | 12979.500 | 1.374210 | 1.362692–1.378077 | not-applicable | 1.366063 | 1.003499 (0.998320–1.005695) |
| standard | `btree-set/working-set/insert/reverse/33911` | 30 | 592341.000 | 3700.000 | 434839.000 | 3840.000 | 0.735242 | 0.729436–0.747143 | not-applicable | 0.743156 | 1.001118 (0.994631–1.010617) |
| standard | `btree-set/working-set/lookup-hit/random/items-33911/queries-4096` | 30 | 155906.500 | 1625.500 | 108856.000 | 3670.000 | 0.687443 | 0.667419–0.706323 | not-applicable | 0.697854 | 0.985822 (0.982885–0.988944) |
| standard | `btree-set/working-set/lookup-hit/sequential/items-33911/queries-4096` | 30 | 114306.000 | 1800.000 | 73256.000 | 2174.500 | 0.634319 | 0.620518–0.641513 | not-applicable | 0.629714 | 0.997873 (0.993727–1.001298) |
| standard | `btree-set/working-set/lookup-hit/skewed-hot/items-33911/queries-4096` | 30 | 88435.500 | 3425.000 | 90281.000 | 609.500 | 1.014334 | 0.969777–1.040583 | not-applicable | 1.025097 | 0.998554 (0.995523–1.003166) |
| standard | `btree-set/working-set/lookup-miss/sequential/items-33911/queries-4096` | 30 | 113471.000 | 1530.000 | 63985.500 | 434.500 | 0.560226 | 0.554484–0.566054 | not-applicable | 0.557260 | 1.002202 (0.996536–1.005311) |
| standard | `btree-set/working-set/remove-random/33911` | 30 | 1591879.000 | 6725.500 | 2343461.500 | 8335.500 | 1.474430 | 1.464291–1.478580 | not-applicable | 1.469452 | 1.001949 (0.999507–1.005245) |
| standard | `btree-set/working-set/remove-sequential/33911` | 30 | 403853.000 | 3294.500 | 544710.000 | 6485.000 | 1.347028 | 1.334940–1.355576 | not-applicable | 1.341899 | 1.000016 (0.992348–1.015374) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/insert-ascending/33911` | 30 | 6502404.500 | 24145.500 | 3070323.000 | 10055.000 | 0.471898 | 0.471271–0.472765 | not-applicable | 0.472745 | 0.999418 (0.995733–1.001730) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/insert-random/33911` | 30 | 4868550.000 | 6216.000 | 3958941.000 | 10859.500 | 0.811906 | 0.810805–0.813819 | not-applicable | 0.813660 | 0.998960 (0.997609–1.001420) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/random/insert-ascending/items-33911/queries-4096` | 30 | 560980.500 | 4710.500 | 336443.500 | 7745.000 | 0.589696 | 0.582885–0.608042 | not-applicable | 0.597694 | 0.996734 (0.990398–0.999847) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/random/insert-random/items-33911/queries-4096` | 30 | 564340.000 | 3795.000 | 361318.500 | 7205.500 | 0.636657 | 0.623351–0.646760 | not-applicable | 0.636693 | 1.000166 (0.996175–1.002859) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/sequential/insert-ascending/items-33911/queries-4096` | 30 | 523425.000 | 5855.000 | 311453.000 | 8480.500 | 0.584579 | 0.579295–0.602033 | not-applicable | 0.588638 | 0.999769 (0.994037–1.005635) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/sequential/insert-random/items-33911/queries-4096` | 30 | 525995.000 | 4740.000 | 338013.000 | 7185.000 | 0.642312 | 0.631378–0.657053 | not-applicable | 0.645732 | 0.999866 (0.995759–1.004508) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/skewed-hot/insert-ascending/items-33911/queries-4096` | 30 | 333343.000 | 3075.000 | 294212.500 | 1295.000 | 0.881048 | 0.873236–0.885410 | not-applicable | 0.880026 | 1.002818 (1.000015–1.007304) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/skewed-hot/insert-random/items-33911/queries-4096` | 30 | 337018.000 | 1345.000 | 338143.000 | 895.000 | 1.002747 | 0.997764–1.004568 | not-applicable | 1.006894 | 0.999467 (0.995540–1.000755) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-miss/ascending/items-33911/queries-4096` | 30 | 543620.000 | 4735.500 | 335908.000 | 8715.500 | 0.614628 | 0.591537–0.621753 | not-applicable | 0.607248 | 0.997497 (0.994256–1.002085) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-miss/random/items-33911/queries-4096` | 30 | 542720.000 | 4470.000 | 361058.500 | 9775.500 | 0.655292 | 0.640508–0.673205 | not-applicable | 0.653258 | 1.001702 (0.998579–1.003125) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/remove-random/insert-ascending/33911` | 30 | 4863250.000 | 13315.500 | 4058212.500 | 3355.500 | 0.833964 | 0.831893–0.835622 | not-applicable | 0.836114 | 1.000797 (0.998017–1.001829) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/remove-random/insert-random/33911` | 30 | 4870005.000 | 9619.000 | 3948111.000 | 8680.500 | 0.811289 | 0.809507–0.812418 | not-applicable | 0.812254 | 1.000730 (0.999036–1.002492) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/remove-sequential/insert-ascending/33911` | 30 | 1582559.500 | 18665.000 | 3637718.000 | 16820.500 | 2.302083 | 2.287309–2.339066 | not-applicable | 2.315840 | 1.003604 (0.995802–1.008804) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/remove-sequential/insert-random/33911` | 30 | 4876305.500 | 8935.500 | 3912770.500 | 4930.000 | 0.802446 | 0.801659–0.803606 | not-applicable | 0.803547 | 1.001091 (0.999715–1.002281) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/insert/random` | 30 | 22025.000 | 1015.000 | 25625.000 | 1080.000 | 1.165373 | 1.156932–1.177688 | not-applicable | 1.148239 | 0.996497 (0.990613–1.001904) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/random/contains-key` | 30 | 167351.500 | 4044.500 | 155041.000 | 4619.000 | 0.899500 | 0.889417–0.909561 | not-applicable | 0.905884 | 0.997349 (0.995042–1.001701) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/random/get` | 30 | 160941.500 | 3209.500 | 157061.500 | 3105.000 | 0.934631 | 0.921373–0.993283 | not-applicable | 0.942401 | 0.998443 (0.996321–1.001779) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/random/get-value` | 30 | 163641.500 | 1880.500 | 171176.500 | 2985.500 | 1.032009 | 0.999060–1.054106 | not-applicable | 1.039436 | 1.004150 (1.000786–1.008732) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/sequential/contains-key` | 30 | 109196.000 | 1515.000 | 103656.000 | 3800.000 | 0.950031 | 0.928210–0.958280 | not-applicable | 0.919714 | 1.008790 (1.001906–1.023922) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/sequential/get` | 30 | 101236.000 | 1175.000 | 100626.000 | 2250.000 | 0.980793 | 0.973695–0.998486 | not-applicable | 0.973045 | 0.996001 (0.992895–1.004916) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/sequential/get-value` | 30 | 103916.000 | 1315.000 | 111106.000 | 1735.000 | 1.072718 | 1.052436–1.084064 | not-applicable | 1.060781 | 1.003053 (0.997352–1.020630) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/skewed-hot/contains-key` | 30 | 82540.500 | 1374.500 | 112021.000 | 1700.000 | 1.336980 | 1.319431–1.370513 | not-applicable | 1.354074 | 0.998839 (0.996960–1.005174) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/skewed-hot/get` | 30 | 83271.000 | 2615.000 | 111251.000 | 1635.000 | 1.331307 | 1.296016–1.346685 | not-applicable | 1.288250 | 0.999913 (0.993757–1.002937) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/skewed-hot/get-value` | 30 | 85481.000 | 1645.500 | 119786.000 | 2235.000 | 1.398047 | 1.354480–1.440408 | not-applicable | 1.441226 | 0.997441 (0.993275–1.000970) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-miss/random/contains-key` | 30 | 180251.500 | 1790.500 | 110711.000 | 2660.000 | 0.595217 | 0.591890–0.628647 | not-applicable | 0.597214 | 0.997804 (0.986438–1.000707) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-miss/random/get` | 30 | 175312.000 | 1800.500 | 110441.000 | 3005.000 | 0.614891 | 0.610587–0.646796 | not-applicable | 0.600603 | 0.999912 (0.991566–1.002016) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/remove/random` | 30 | 29575.000 | 2465.000 | 34250.000 | 6085.000 | 1.209857 | 0.894244–1.345367 | not-applicable | 1.191146 | 1.023220 (1.014394–1.039256) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/update/random` | 30 | 54345.000 | 2805.500 | 72995.500 | 3929.500 | 1.379486 | 1.273881–1.483476 | not-applicable | 1.362918 | 0.988676 (0.969383–0.996290) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/insert/random` | 30 | 21090.000 | 1135.000 | 23695.000 | 629.500 | 1.131309 | 1.118577–1.141151 | not-applicable | 1.149822 | 0.987611 (0.981728–0.997598) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/random/contains-key` | 30 | 150396.000 | 3830.000 | 154911.000 | 4330.500 | 0.981821 | 0.975842–1.025362 | not-applicable | 0.997907 | 1.001394 (0.998325–1.003209) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/random/get` | 30 | 161301.500 | 3405.000 | 152711.500 | 4204.500 | 0.925286 | 0.912888–0.964885 | not-applicable | 0.908343 | 0.998803 (0.995796–1.004367) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/random/get-value` | 30 | 150086.500 | 4215.500 | 155221.500 | 3555.000 | 1.025301 | 0.994979–1.071864 | not-applicable | 1.024655 | 1.003167 (1.001159–1.005320) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/sequential/contains-key` | 30 | 94256.000 | 2450.000 | 98481.000 | 2565.000 | 1.042547 | 1.013729–1.055650 | not-applicable | 1.035455 | 0.996860 (0.991383–1.005784) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/sequential/get` | 30 | 106345.500 | 1255.000 | 97231.000 | 2285.000 | 0.904871 | 0.901629–0.916442 | not-applicable | 0.885696 | 1.003767 (0.998998–1.005350) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/sequential/get-value` | 30 | 93946.000 | 1745.500 | 92760.500 | 1580.500 | 0.975195 | 0.962645–1.015417 | not-applicable | 0.974164 | 1.002065 (1.000863–1.006400) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/skewed-hot/contains-key` | 30 | 78060.500 | 2140.000 | 109361.000 | 1165.000 | 1.388930 | 1.347545–1.411425 | not-applicable | 1.414691 | 0.994765 (0.993257–0.999088) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/skewed-hot/get` | 30 | 82646.000 | 1650.000 | 109131.000 | 1300.000 | 1.315609 | 1.287700–1.330474 | not-applicable | 1.335021 | 0.991220 (0.982581–0.997652) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/skewed-hot/get-value` | 30 | 78861.000 | 4345.500 | 111706.000 | 1405.000 | 1.397417 | 1.292697–1.457228 | not-applicable | 1.430515 | 0.995645 (0.992541–1.003734) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-miss/random/contains-key` | 30 | 165362.000 | 2905.000 | 110521.000 | 2485.000 | 0.655103 | 0.641352–0.688592 | not-applicable | 0.653189 | 1.002390 (0.999161–1.005276) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-miss/random/get` | 30 | 175761.500 | 2110.000 | 112191.000 | 2675.000 | 0.632098 | 0.606450–0.647141 | not-applicable | 0.611266 | 1.001124 (0.996837–1.008468) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/remove/random` | 30 | 27471.000 | 2169.500 | 35815.000 | 3845.000 | 1.301959 | 1.167277–1.503479 | not-applicable | 1.453685 | 1.006295 (0.989265–1.027417) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/update/random` | 30 | 51420.500 | 1940.000 | 69355.500 | 5415.000 | 1.311083 | 1.231270–1.480288 | not-applicable | 1.373014 | 0.990707 (0.985085–0.997614) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/insert/random` | 30 | 21070.500 | 1500.000 | 21965.500 | 1240.500 | 1.074865 | 1.046037–1.097371 | not-applicable | 1.067227 | 1.006046 (0.994215–1.011986) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/random/contains-key` | 30 | 141991.000 | 2700.500 | 112121.000 | 3775.000 | 0.767338 | 0.746981–0.802019 | not-applicable | 0.771564 | 1.000608 (0.990677–1.006360) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/random/get` | 30 | 144156.500 | 3915.000 | 111246.000 | 3245.000 | 0.745474 | 0.725120–0.775392 | not-applicable | 0.739048 | 1.000166 (0.994689–1.004448) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/random/get-value` | 30 | 153526.500 | 4725.500 | 130606.000 | 4435.500 | 0.788690 | 0.777827–0.876907 | not-applicable | 0.781982 | 1.003334 (0.999016–1.012957) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/sequential/contains-key` | 30 | 103511.000 | 2780.000 | 74340.500 | 5114.500 | 0.706358 | 0.663056–0.755319 | not-applicable | 0.681858 | 1.008423 (1.003908–1.015940) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/sequential/get` | 30 | 107976.000 | 4145.500 | 72205.500 | 3919.500 | 0.649959 | 0.641386–0.692939 | not-applicable | 0.650682 | 1.004237 (0.999932–1.007366) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/sequential/get-value` | 30 | 108476.000 | 3120.000 | 89356.000 | 2230.500 | 0.830651 | 0.812210–0.841591 | not-applicable | 0.824668 | 1.006285 (0.998509–1.018919) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/skewed-hot/contains-key` | 30 | 66731.000 | 1780.000 | 89621.000 | 610.000 | 1.329635 | 1.245025–1.359808 | not-applicable | 1.331429 | 1.000332 (0.996756–1.008275) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/skewed-hot/get` | 30 | 68945.500 | 4694.500 | 89370.500 | 390.000 | 1.234434 | 1.127703–1.316311 | not-applicable | 1.294451 | 1.001957 (0.996765–1.003883) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/skewed-hot/get-value` | 30 | 70215.500 | 2355.000 | 96930.500 | 449.500 | 1.354848 | 1.288049–1.397602 | not-applicable | 1.350885 | 1.001443 (0.996260–1.003265) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-miss/random/contains-key` | 30 | 143576.500 | 3025.000 | 74375.500 | 930.500 | 0.515171 | 0.507139–0.523829 | not-applicable | 0.514571 | 0.998529 (0.996831–1.001466) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-miss/random/get` | 30 | 151551.000 | 5790.000 | 74450.500 | 840.000 | 0.487686 | 0.473390–0.498012 | not-applicable | 0.491540 | 0.998242 (0.995904–1.001835) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/remove/random` | 30 | 27855.000 | 1924.500 | 31860.000 | 3004.500 | 1.192293 | 1.111015–1.202951 | not-applicable | 1.175586 | 1.000338 (0.996452–1.009402) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/update/random` | 30 | 49090.000 | 5975.000 | 61985.500 | 3379.500 | 1.204111 | 1.167904–1.500330 | not-applicable | 1.227952 | 1.000081 (0.991268–1.001701) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/insert/random` | 30 | 19920.000 | 1374.500 | 22355.000 | 1249.500 | 1.143818 | 1.118767–1.170614 | not-applicable | 1.131617 | 1.002929 (0.998259–1.009552) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/random/contains-key` | 30 | 137261.500 | 3075.500 | 107106.000 | 2620.000 | 0.771144 | 0.752992–0.781856 | not-applicable | 0.765931 | 1.003445 (1.000271–1.008855) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/random/get` | 30 | 138401.000 | 3035.000 | 106106.000 | 2655.000 | 0.755501 | 0.716394–0.781472 | not-applicable | 0.753205 | 1.003279 (0.999632–1.008751) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/random/get-value` | 30 | 141926.000 | 3440.000 | 111076.000 | 3200.000 | 0.757255 | 0.744127–0.795813 | not-applicable | 0.763671 | 1.000764 (0.997795–1.006238) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/sequential/contains-key` | 30 | 98011.000 | 2955.000 | 69836.000 | 2405.000 | 0.700787 | 0.693407–0.715343 | not-applicable | 0.708853 | 0.992071 (0.977473–1.001267) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/sequential/get` | 30 | 97586.000 | 2525.000 | 69245.000 | 2560.500 | 0.683906 | 0.670824–0.709130 | not-applicable | 0.690805 | 1.000870 (0.997072–1.003732) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/sequential/get-value` | 30 | 97476.000 | 2295.000 | 69811.000 | 1919.500 | 0.701266 | 0.686097–0.709988 | not-applicable | 0.694105 | 1.001066 (0.999284–1.006081) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/skewed-hot/contains-key` | 30 | 67150.000 | 3790.500 | 89416.000 | 340.000 | 1.330641 | 1.252465–1.370076 | not-applicable | 1.309453 | 1.000840 (0.998772–1.003869) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/skewed-hot/get` | 30 | 67536.000 | 1765.000 | 89045.500 | 385.000 | 1.321243 | 1.208406–1.334816 | not-applicable | 1.317789 | 0.998200 (0.993400–1.002018) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/skewed-hot/get-value` | 30 | 69835.500 | 2200.500 | 90501.000 | 425.000 | 1.291624 | 1.244217–1.324019 | not-applicable | 1.247744 | 1.002618 (0.994561–1.018550) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-miss/random/contains-key` | 30 | 137506.500 | 2799.500 | 71750.000 | 550.000 | 0.518991 | 0.514120–0.526226 | not-applicable | 0.516515 | 0.996419 (0.994553–1.000345) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-miss/random/get` | 30 | 139956.000 | 2790.500 | 71990.500 | 660.500 | 0.510890 | 0.504453–0.515441 | not-applicable | 0.507910 | 1.002865 (0.998408–1.007339) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/remove/random` | 30 | 24690.000 | 1340.000 | 30370.500 | 2460.500 | 1.238514 | 1.204730–1.258478 | not-applicable | 1.248780 | 0.998799 (0.991440–1.005929) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/update/random` | 30 | 48170.000 | 1105.000 | 59210.500 | 1600.500 | 1.225577 | 1.208846–1.264404 | not-applicable | 1.228964 | 1.005162 (0.997064–1.006462) |
| layout | `btree/layout/set/key-32-bytes/working-set/33911/insert/random` | 30 | 16235.000 | 540.000 | 21770.000 | 575.000 | 1.311402 | 1.292778–1.336199 | not-applicable | 1.307107 | 0.997860 (0.988998–1.003242) |
| layout | `btree/layout/set/key-32-bytes/working-set/33911/lookup-hit/random` | 30 | 155846.000 | 2030.500 | 153736.500 | 3664.500 | 0.970360 | 0.942162–0.995868 | not-applicable | 0.959932 | 1.004733 (1.001979–1.017569) |
| layout | `btree/layout/set/key-32-bytes/working-set/33911/lookup-hit/sequential` | 30 | 101695.500 | 2525.500 | 97786.000 | 2385.000 | 0.959641 | 0.940934–0.965825 | not-applicable | 0.952180 | 0.997100 (0.991638–1.005288) |
| layout | `btree/layout/set/key-32-bytes/working-set/33911/lookup-hit/skewed-hot` | 30 | 81791.000 | 2995.500 | 109861.000 | 865.000 | 1.333033 | 1.308060–1.367930 | not-applicable | 1.345882 | 1.002689 (0.998720–1.006367) |
| layout | `btree/layout/set/key-32-bytes/working-set/33911/lookup-miss/random` | 30 | 179512.000 | 4455.000 | 111511.000 | 2365.000 | 0.612274 | 0.600797–0.621812 | not-applicable | 0.615356 | 1.000679 (0.999822–1.013151) |
| layout | `btree/layout/set/key-32-bytes/working-set/33911/remove/random` | 30 | 26151.000 | 2549.500 | 28400.000 | 5720.000 | 1.181060 | 0.967506–1.281507 | not-applicable | 1.232664 | 0.987790 (0.954420–1.006468) |
| layout | `btree/layout/set/key-32-bytes/working-set/33911/update/random` | 30 | 47695.500 | 3610.500 | 61175.500 | 4065.000 | 1.256034 | 1.181297–1.423968 | not-applicable | 1.401862 | 0.986390 (0.978683–0.995368) |
| layout | `btree/layout/set/key-4-bytes/working-set/33911/insert/random` | 30 | 18130.000 | 1284.500 | 20950.000 | 954.500 | 1.203321 | 1.156169–1.216084 | not-applicable | 1.187997 | 1.007022 (1.002338–1.010232) |
| layout | `btree/layout/set/key-4-bytes/working-set/33911/lookup-hit/random` | 30 | 156466.500 | 1920.000 | 106406.000 | 3090.000 | 0.669610 | 0.659888–0.686572 | not-applicable | 0.679722 | 0.990983 (0.958710–0.998594) |
| layout | `btree/layout/set/key-4-bytes/working-set/33911/lookup-hit/sequential` | 30 | 111151.000 | 1855.000 | 69126.000 | 2394.000 | 0.617967 | 0.608852–0.629063 | not-applicable | 0.620290 | 0.991731 (0.982409–0.997794) |
| layout | `btree/layout/set/key-4-bytes/working-set/33911/lookup-hit/skewed-hot` | 30 | 86186.000 | 2580.500 | 89595.500 | 555.500 | 1.035608 | 0.985950–1.050835 | not-applicable | 0.997739 | 1.000004 (0.997519–1.002124) |
| layout | `btree/layout/set/key-4-bytes/working-set/33911/lookup-miss/random` | 30 | 159457.000 | 1530.500 | 70856.000 | 260.500 | 0.443848 | 0.437447–0.447591 | not-applicable | 0.442595 | 1.000423 (0.998368–1.002039) |
| layout | `btree/layout/set/key-4-bytes/working-set/33911/remove/random` | 30 | 22670.000 | 1804.500 | 18635.000 | 4779.500 | 0.859364 | 0.717693–0.935888 | not-applicable | 0.848195 | 0.995296 (0.987837–1.001891) |
| layout | `btree/layout/set/key-4-bytes/working-set/33911/update/random` | 30 | 45511.000 | 796.000 | 58150.000 | 785.000 | 1.291438 | 1.264862–1.313512 | not-applicable | 1.294139 | 0.991199 (0.988771–0.994717) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/insert-ascending/33911` | 30 | 1193881.000 | 15070.000 | 1109800.000 | 3105.000 | 0.930589 | 0.927119–0.944376 | not-applicable | 0.949247 | 0.982697 (0.980559–0.985685) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/insert-random/33911` | 30 | 2078289.000 | 6115.500 | 2892827.000 | 8205.000 | 1.394474 | 1.388030–1.397455 | not-applicable | 1.404934 | 0.993906 (0.988336–0.999370) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/random/insert-ascending/items-33911/queries-4096` | 30 | 174331.000 | 2959.000 | 160801.000 | 4624.500 | 0.909009 | 0.893073–0.931808 | not-applicable | 0.931392 | 1.001966 (0.998099–1.004540) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/random/insert-random/items-33911/queries-4096` | 30 | 172836.500 | 2545.000 | 205111.500 | 7305.000 | 1.169298 | 1.143086–1.228639 | not-applicable | 1.178812 | 0.991871 (0.987459–0.995318) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/sequential/insert-ascending/items-33911/queries-4096` | 30 | 99331.000 | 1745.500 | 102216.000 | 2835.000 | 1.012089 | 1.000841–1.029112 | not-applicable | 1.006722 | 1.005422 (1.002770–1.010591) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/sequential/insert-random/items-33911/queries-4096` | 30 | 100606.000 | 1920.500 | 161742.000 | 5005.500 | 1.598016 | 1.578563–1.638785 | not-applicable | 1.599395 | 0.993394 (0.989220–1.011129) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/skewed-hot/insert-ascending/items-33911/queries-4096` | 30 | 85731.000 | 2190.000 | 110261.000 | 1495.000 | 1.279330 | 1.245300–1.293989 | not-applicable | 1.273587 | 1.003294 (0.996669–1.005664) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/skewed-hot/insert-random/items-33911/queries-4096` | 30 | 87916.000 | 3390.000 | 147271.500 | 1920.000 | 1.691958 | 1.646388–1.713096 | not-applicable | 1.651555 | 0.999797 (0.994601–1.003867) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-miss/ascending/items-33911/queries-4096` | 30 | 117441.000 | 1460.000 | 90215.500 | 250.000 | 0.771114 | 0.759394–0.773061 | not-applicable | 0.777869 | 1.002111 (0.997902–1.005169) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-miss/random/items-33911/queries-4096` | 30 | 116711.500 | 1520.000 | 143976.500 | 2085.000 | 1.234948 | 1.215032–1.246248 | not-applicable | 1.232129 | 0.994102 (0.989441–0.998560) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/remove-random/insert-ascending/33911` | 30 | 1976358.000 | 12670.000 | 3269735.000 | 18290.500 | 1.656032 | 1.649068–1.662362 | not-applicable | 1.649809 | 1.007656 (0.999445–1.012756) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/remove-random/insert-random/33911` | 30 | 1991658.000 | 5105.000 | 3101888.000 | 14375.500 | 1.556493 | 1.551865–1.564681 | not-applicable | 1.555073 | 1.003467 (1.000721–1.009589) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/remove-sequential/insert-ascending/33911` | 30 | 1209831.500 | 85220.500 | 1122435.500 | 2810.000 | 0.936243 | 0.894410–0.962437 | not-applicable | 1.234800 | 0.984833 (0.975706–0.993511) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/remove-sequential/insert-random/33911` | 30 | 1988213.000 | 8075.000 | 3072343.000 | 14710.000 | 1.543895 | 1.539141–1.548585 | not-applicable | 1.546666 | 1.003463 (1.001361–1.008689) |
| standard | `btree/working-set/insert/ascending/33911` | 30 | 962294.000 | 8176.000 | 907118.000 | 5249.500 | 0.947850 | 0.942402–0.952668 | not-applicable | 0.951983 | 0.996596 (0.994362–0.999380) |
| standard | `btree/working-set/insert/random/33911` | 30 | 1768626.500 | 10564.500 | 2383527.000 | 15895.000 | 1.349639 | 1.344415–1.352963 | not-applicable | 1.348185 | 0.997710 (0.994964–0.998845) |
| standard | `btree/working-set/insert/reverse/33911` | 30 | 597436.000 | 10404.500 | 482139.500 | 7665.500 | 0.815768 | 0.802378–0.829400 | not-applicable | 0.788107 | 1.008636 (0.995725–1.024436) |
| standard | `btree/working-set/lookup-hit/random/items-33911/queries-4096` | 30 | 158481.000 | 2639.500 | 113211.000 | 4320.000 | 0.692847 | 0.669846–0.722825 | not-applicable | 0.688026 | 0.997742 (0.993889–1.002171) |
| standard | `btree/working-set/lookup-hit/sequential/items-33911/queries-4096` | 30 | 115071.000 | 1250.000 | 72816.000 | 3205.000 | 0.630088 | 0.606923–0.645316 | not-applicable | 0.635864 | 0.999173 (0.993885–1.007073) |
| standard | `btree/working-set/lookup-hit/skewed-hot/items-33911/queries-4096` | 30 | 88995.500 | 3414.500 | 90496.000 | 510.000 | 1.019621 | 0.965041–1.036016 | not-applicable | 1.022187 | 1.000771 (0.998789–1.008612) |
| standard | `btree/working-set/lookup-miss/sequential/items-33911/queries-4096` | 30 | 113891.000 | 1585.000 | 62425.000 | 705.000 | 0.546129 | 0.539988–0.550029 | not-applicable | 0.554637 | 0.989171 (0.924923–0.992135) |
| standard | `btree/working-set/remove-random/33911` | 30 | 2016294.000 | 10470.500 | 2530408.500 | 7281.000 | 1.254148 | 1.250212–1.258839 | not-applicable | 1.252746 | 0.999649 (0.997373–1.001948) |
| standard | `btree/working-set/remove-sequential/33911` | 30 | 455569.000 | 5335.000 | 638540.500 | 6595.500 | 1.395902 | 1.377713–1.410756 | not-applicable | 1.454704 | 0.975712 (0.950998–0.991181) |

复现：`python3 scripts/bench-tree.py --tree btree --baseline-commit 90bea1fa74913f777e91702c3a751087d5fe87bb --working-set small --part all --seed 0x4a6f792120261209`。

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
