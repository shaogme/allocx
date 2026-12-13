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

本次记录日期：2026-12-12。树 `btree`，模式 `small`，group `all`，LLC 33,554,432 bytes，seed `0x4a6f792120261209`，CPU affinity `0`。运行方式：six interleaved baseline/candidate rounds。CPU `AMD Ryzen 9 7950X 16-Core Processor`；Rust `1.100.1`；Cargo `cargo 1.100.1 (3acc79c0c 2026-11-05)`；target `x86_64-unknown-linux-gnu`；kernel `Linux 7.3.6-xanmod1`；allocator `System; allocx reports Release default helper and prefix-only System.realloc override with helper fallback for other ranges; std same-capability growth uses GlobalAlloc allocate/copy/deallocate; std native reference uses System.realloc`；optimization `profile=bench;opt-level=3 (Cargo default);debug-assertions=false (Cargo default);codegen-units=default;lto=false (Cargo default);RUSTFLAGS=unset`。所选 allocx tree workload 与标准库逐项配对；正式 timing diagnostics 为 `disabled`。

本次记录 `not-applicable`。small 工作集的 gate 固定为 `not-applicable`。full 工作集的性能条件为 `not-applicable`；整体验收为 `not-applicable`，因为空间成本与独立安全验收不由本 driver 判定。单组运行与 small 运行不产生 gate 结论。

Candidate source fingerprint `cc58d2a164ea81ebc584a74f2e9c5bef5fa1e785f375f5b8d1d14b6d9d6d0488`；baseline source fingerprint `4b821f4b379147a3bf30269443b43b4eca611bfa1246b528e7ecd41b9b264ad3`；benchmark fingerprint `d2fe0260d6f838b56d120ecc135c2bd01d6c0b175f0b84077757ced792f052a8`；measurement fingerprint `e4240e7ca3d2e8b080dbff486f6ba57b24b448c2ddb24e137dab6a09cba5ea51`。基线提交：`4180fc25da6335509f88753b672670d7f1de8636`。原始日志、预检 profile、冻结 workload plan 和 JSON 摘要保存在 `/tmp/allocx-tree-20261212T172207Z`。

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
| standard | `btree-api/map/clear/33911` | 30 | 228683.000 | 691.000 | 96191.000 | 920.000 | 0.420576 | 0.417230–0.422614 | not-applicable | 0.417269 | 1.007142 (1.002562–1.009858) |
| standard | `btree-api/map/clone/33911` | 30 | 54615.500 | 195.000 | 55730.500 | 380.500 | 1.021664 | 1.017109–1.031048 | not-applicable | 1.019968 | 0.987823 (0.973689–0.995169) |
| standard | `btree-api/map/get-mut/33911` | 30 | 675832.500 | 4360.000 | 957005.000 | 6124.500 | 1.416429 | 1.398873–1.425637 | not-applicable | 1.407351 | 0.999713 (0.995536–1.008052) |
| standard | `btree-api/map/iterate-interleaved-ends/33911` | 30 | 36651.000 | 266.000 | 69251.000 | 2049.500 | 1.865431 | 1.847941–1.892064 | not-applicable | 1.849826 | 1.002745 (0.878347–1.144386) |
| standard | `btree-api/map/iterate-nth-back/33911` | 30 | 17715.000 | 100.000 | 31865.500 | 285.000 | 1.796953 | 1.793513–1.798782 | not-applicable | 1.806138 | 0.985153 (0.886515–1.111651) |
| standard | `btree-api/map/iterate-nth/33911` | 30 | 15140.500 | 290.500 | 32955.000 | 259.500 | 2.194226 | 2.181068–2.197146 | not-applicable | 2.223421 | 0.983859 (0.883980–1.158032) |
| standard | `btree-api/map/iterate/33911` | 30 | 20180.000 | 64.500 | 66381.000 | 695.000 | 3.272497 | 3.260065–3.289107 | not-applicable | 3.204977 | 0.984583 (0.938079–1.147566) |
| standard | `btree-api/map/pop-first/33911` | 30 | 491275.500 | 5449.500 | 482600.000 | 17535.000 | 0.972064 | 0.950302–0.998321 | not-applicable | 0.955953 | 0.995360 (0.988407–1.014603) |
| standard | `btree-api/map/pop-last/33911` | 30 | 507160.500 | 6150.000 | 498315.000 | 13880.000 | 0.964540 | 0.951083–0.981558 | not-applicable | 0.961221 | 0.996101 (0.980429–1.005466) |
| standard | `btree-api/map/range-hit/33911` | 30 | 12765.000 | 134.500 | 37205.500 | 334.500 | 2.898561 | 2.876995–2.927214 | not-applicable | 2.904990 | 1.002850 (0.997687–1.007070) |
| standard | `btree-api/map/range-miss/33911` | 30 | 40.065 | 3.224 | 101.484 | 9.156 | 2.209914 | 2.102847–2.583319 | not-applicable | 2.491915 | 0.992516 (0.858183–1.022243) |
| standard | `btree-api/map/range-nth-back/33911` | 30 | 6812.500 | 32.500 | 18747.750 | 767.500 | 2.745525 | 2.687907–2.807409 | not-applicable | 2.726019 | 0.992538 (0.961392–1.013400) |
| standard | `btree-api/map/range-nth/33911` | 30 | 8015.000 | 37.250 | 19330.500 | 387.750 | 2.417793 | 2.377946–2.460345 | not-applicable | 2.461058 | 0.984112 (0.970094–1.004229) |
| standard | `btree-api/set/iterate-interleaved-ends/33911` | 30 | 25010.000 | 2874.500 | 69316.000 | 1580.500 | 3.033371 | 2.975601–3.092906 | not-applicable | 3.094175 | 1.005499 (0.977402–1.154574) |
| standard | `btree-api/set/iterate-nth-back/33911` | 30 | 17620.500 | 90.500 | 35875.500 | 270.000 | 2.036923 | 2.033666–2.039418 | not-applicable | 2.322245 | 0.998189 (0.893889–1.208702) |
| standard | `btree-api/set/iterate-nth/33911` | 30 | 14980.000 | 184.500 | 32620.500 | 545.000 | 2.161606 | 2.152299–2.169108 | not-applicable | 2.138610 | 1.013442 (0.899256–1.141077) |
| standard | `btree-api/set/iterate/33911` | 30 | 24145.500 | 125.500 | 65120.000 | 974.000 | 2.687843 | 2.679038–2.700820 | not-applicable | 2.677969 | 1.006281 (0.904306–1.144118) |
| standard | `btree-api/set/pop-first/33911` | 30 | 388789.500 | 7605.000 | 482680.000 | 24315.000 | 1.220921 | 1.195574–1.230898 | not-applicable | 1.218904 | 0.990337 (0.892376–1.104336) |
| standard | `btree-api/set/pop-last/33911` | 30 | 395834.000 | 6985.000 | 516720.000 | 28055.000 | 1.267729 | 1.252500–1.303127 | not-applicable | 1.300270 | 0.987068 (0.933103–1.118061) |
| standard | `btree-api/set/range-hit/33911` | 30 | 9755.000 | 145.000 | 44365.000 | 605.000 | 4.554297 | 4.545600–4.562687 | not-applicable | 4.543732 | 0.998538 (0.896502–1.124530) |
| standard | `btree-api/set/range-miss/33911` | 30 | 47.916 | 12.480 | 99.405 | 8.302 | 1.841123 | 1.762850–2.525032 | not-applicable | 3.038120 | 1.049062 (0.875542–1.118065) |
| standard | `btree-api/set/range-nth-back/33911` | 30 | 7032.750 | 120.250 | 20928.250 | 380.250 | 2.974354 | 2.953594–2.987554 | not-applicable | 2.977053 | 1.002531 (0.987820–1.135609) |
| standard | `btree-api/set/range-nth/33911` | 30 | 6377.500 | 895.000 | 20985.250 | 287.250 | 3.362832 | 3.107904–3.766469 | not-applicable | 3.705541 | 0.988716 (0.909333–1.007475) |
| standard | `btree-set/working-set/insert/ascending/33911` | 30 | 977385.000 | 48561.500 | 1321474.000 | 13861.000 | 1.379045 | 1.323625–1.399718 | not-applicable | 1.392596 | 0.939957 (0.865272–0.972921) |
| standard | `btree-set/working-set/insert/random/33911` | 30 | 1653523.000 | 9665.000 | 2651024.000 | 13115.500 | 1.603720 | 1.596092–1.614309 | not-applicable | 1.597112 | 0.983760 (0.886292–1.005954) |
| standard | `btree-set/working-set/insert/reverse/33911` | 30 | 566891.000 | 7840.000 | 1169952.500 | 12815.000 | 2.047785 | 2.027383–2.073403 | not-applicable | 2.112202 | 0.863664 (0.824792–0.927657) |
| standard | `btree-set/working-set/lookup-hit/random/items-33911/queries-4096` | 30 | 167636.500 | 3020.000 | 250558.000 | 2234.500 | 1.496722 | 1.479665–1.567307 | not-applicable | 1.564877 | 0.958909 (0.856930–0.966708) |
| standard | `btree-set/working-set/lookup-hit/sequential/items-33911/queries-4096` | 30 | 117401.500 | 1565.500 | 162821.500 | 745.000 | 1.381801 | 1.349393–1.393364 | not-applicable | 1.371118 | 1.002078 (0.863785–1.011945) |
| standard | `btree-set/working-set/lookup-hit/skewed-hot/items-33911/queries-4096` | 30 | 98291.000 | 1265.000 | 143412.000 | 3080.500 | 1.456329 | 1.446295–1.474886 | not-applicable | 1.467379 | 0.995000 (0.888036–1.004543) |
| standard | `btree-set/working-set/lookup-miss/sequential/items-33911/queries-4096` | 30 | 118941.500 | 1085.500 | 187687.000 | 9375.000 | 1.553274 | 1.469358–1.579102 | not-applicable | 1.464844 | 0.990442 (0.874832–1.003853) |
| standard | `btree-set/working-set/remove-random/33911` | 30 | 1629333.000 | 7635.000 | 2884546.000 | 11499.500 | 1.770939 | 1.765772–1.781796 | not-applicable | 1.774044 | 0.991119 (0.888312–1.000229) |
| standard | `btree-set/working-set/remove-sequential/33911` | 30 | 416984.500 | 2725.000 | 1169952.500 | 13765.000 | 2.799080 | 2.775894–2.831341 | not-applicable | 2.797519 | 0.961226 (0.833051–1.002295) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/insert-ascending/33911` | 30 | 6497450.000 | 13949.500 | 3643179.000 | 17190.000 | 0.560796 | 0.559715–0.562944 | not-applicable | 0.550716 | 1.017197 (1.011503–1.023008) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/insert-random/33911` | 30 | 4884662.500 | 9965.500 | 4451378.000 | 15240.500 | 0.910864 | 0.909845–0.914212 | not-applicable | 0.910221 | 1.001079 (0.996207–1.007353) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/random/insert-ascending/items-33911/queries-4096` | 30 | 571266.500 | 5895.000 | 427904.500 | 6655.000 | 0.745549 | 0.734627–0.763923 | not-applicable | 0.741622 | 0.998690 (0.993385–1.005015) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/random/insert-random/items-33911/queries-4096` | 30 | 571486.000 | 5235.000 | 431974.500 | 7539.500 | 0.752797 | 0.742390–0.771189 | not-applicable | 0.753172 | 0.996806 (0.994944–1.001978) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/sequential/insert-ascending/items-33911/queries-4096` | 30 | 528841.000 | 5430.000 | 388134.500 | 7934.500 | 0.728906 | 0.710562–0.744068 | not-applicable | 0.742174 | 0.998984 (0.995502–1.001866) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/sequential/insert-random/items-33911/queries-4096` | 30 | 529330.500 | 3295.000 | 398429.000 | 7305.000 | 0.754463 | 0.727649–0.764390 | not-applicable | 0.745381 | 1.001899 (0.996880–1.005580) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/skewed-hot/insert-ascending/items-33911/queries-4096` | 30 | 344323.500 | 4510.500 | 359309.000 | 1470.000 | 1.041859 | 1.039626–1.056002 | not-applicable | 1.044165 | 1.003758 (1.002422–1.004959) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/skewed-hot/insert-random/items-33911/queries-4096` | 30 | 345118.500 | 4025.000 | 380634.000 | 2255.000 | 1.110297 | 1.098831–1.121632 | not-applicable | 1.097203 | 1.004091 (1.002675–1.008158) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-miss/ascending/items-33911/queries-4096` | 30 | 553976.000 | 3080.000 | 422490.000 | 11170.000 | 0.765786 | 0.735097–0.776759 | not-applicable | 0.754101 | 1.000755 (0.996055–1.002983) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-miss/random/items-33911/queries-4096` | 30 | 553421.000 | 3795.500 | 425349.500 | 8269.500 | 0.763499 | 0.747361–0.782071 | not-applicable | 0.780932 | 0.995645 (0.989367–1.001783) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/remove-random/insert-ascending/33911` | 30 | 4875153.000 | 9905.500 | 4757721.500 | 97786.500 | 0.976113 | 0.966473–0.989476 | not-applicable | 0.970077 | 1.003101 (0.982201–1.018691) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/remove-random/insert-random/33911` | 30 | 4865938.000 | 7785.000 | 4636399.500 | 100826.500 | 0.953979 | 0.941514–0.964994 | not-applicable | 0.940443 | 0.999827 (0.986829–1.012786) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/remove-sequential/insert-ascending/33911` | 30 | 1540417.000 | 22645.500 | 4550225.000 | 64911.000 | 2.920608 | 2.865647–2.969153 | not-applicable | 2.884748 | 0.993689 (0.986450–1.024425) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/remove-sequential/insert-random/33911` | 30 | 4877301.500 | 10104.000 | 4605980.000 | 94801.500 | 0.946706 | 0.932023–0.960386 | not-applicable | 0.935004 | 1.000674 (0.987385–1.006620) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/insert/random` | 30 | 25180.500 | 2940.000 | 36785.500 | 4415.500 | 1.562134 | 1.516251–1.595762 | not-applicable | 1.575111 | 1.015202 (0.877451–1.175264) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/random/contains-key` | 30 | 174766.500 | 6830.000 | 298983.500 | 16030.500 | 1.712012 | 1.625120–1.749765 | not-applicable | 1.679561 | 1.017201 (0.925550–1.149047) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/random/get` | 30 | 184767.000 | 7395.000 | 291448.000 | 14365.000 | 1.588707 | 1.515618–1.637049 | not-applicable | 1.580247 | 1.007876 (0.894042–1.103484) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/random/get-value` | 30 | 189672.000 | 8390.000 | 301473.500 | 15195.000 | 1.585192 | 1.518918–1.637188 | not-applicable | 1.587294 | 0.993182 (0.914481–1.136868) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/sequential/contains-key` | 30 | 109101.000 | 5815.000 | 188327.000 | 7510.000 | 1.726841 | 1.680665–1.754957 | not-applicable | 1.728470 | 1.033329 (0.872920–1.199366) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/sequential/get` | 30 | 114811.500 | 2145.000 | 184322.000 | 4170.000 | 1.607952 | 1.584221–1.614929 | not-applicable | 1.610981 | 1.007168 (0.883237–1.146035) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/sequential/get-value` | 30 | 116011.500 | 1680.000 | 184492.000 | 5500.500 | 1.554850 | 1.538118–1.575433 | not-applicable | 1.558341 | 1.027393 (0.875692–1.129406) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/skewed-hot/contains-key` | 30 | 88956.000 | 4520.000 | 140112.000 | 10345.500 | 1.532369 | 1.491783–1.622038 | not-applicable | 1.541690 | 0.998053 (0.883170–1.139052) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/skewed-hot/get` | 30 | 95461.000 | 5570.000 | 142662.000 | 11336.000 | 1.497316 | 1.426137–1.557112 | not-applicable | 1.469519 | 1.005873 (0.945899–1.131531) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/skewed-hot/get-value` | 30 | 98176.000 | 5765.000 | 148406.500 | 10800.000 | 1.504695 | 1.410545–1.579738 | not-applicable | 1.413935 | 1.003560 (0.878601–1.134041) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-miss/random/contains-key` | 30 | 191818.000 | 7596.000 | 311514.000 | 16071.000 | 1.561507 | 1.539263–1.673758 | not-applicable | 1.600094 | 1.009292 (0.906347–1.138208) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-miss/random/get` | 30 | 199827.500 | 8235.500 | 310423.500 | 14100.000 | 1.557004 | 1.499671–1.612007 | not-applicable | 1.507385 | 1.003545 (0.892745–1.142296) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/remove/random` | 30 | 32100.500 | 3155.500 | 51120.000 | 7024.500 | 1.555479 | 1.366979–1.894417 | not-applicable | 1.527604 | 1.120657 (0.966417–1.271645) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/update/random` | 30 | 56406.000 | 4054.500 | 97156.000 | 9595.000 | 1.642031 | 1.552066–1.885456 | not-applicable | 1.620100 | 1.009782 (0.922858–1.184310) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/insert/random` | 30 | 23030.000 | 2194.500 | 37101.000 | 3870.500 | 1.624440 | 1.595538–1.658141 | not-applicable | 1.531063 | 1.024736 (0.903637–1.222662) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/random/contains-key` | 30 | 166256.500 | 8614.500 | 295823.500 | 14835.500 | 1.747646 | 1.722215–1.836304 | not-applicable | 1.767034 | 1.002338 (0.880203–1.140987) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/random/get` | 30 | 170937.000 | 6440.000 | 293628.000 | 13105.000 | 1.711371 | 1.673711–1.784834 | not-applicable | 1.708817 | 0.999117 (0.882395–1.112789) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/random/get-value` | 30 | 164522.000 | 5555.500 | 295863.500 | 14960.000 | 1.786549 | 1.743859–1.852707 | not-applicable | 1.765047 | 1.019191 (0.901456–1.158735) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/sequential/contains-key` | 30 | 98971.000 | 1040.000 | 182647.000 | 4595.500 | 1.828372 | 1.820578–1.847539 | not-applicable | 1.814670 | 1.005046 (0.897325–1.137456) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/sequential/get` | 30 | 106901.500 | 7995.000 | 179926.500 | 2069.500 | 1.765786 | 1.687801–1.793330 | not-applicable | 1.735320 | 1.007116 (0.886595–1.115452) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/sequential/get-value` | 30 | 97966.000 | 2885.000 | 169807.000 | 2335.500 | 1.725277 | 1.710390–1.732345 | not-applicable | 1.728818 | 1.012950 (0.861449–1.146770) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/skewed-hot/contains-key` | 30 | 89386.000 | 7285.000 | 144262.000 | 8760.500 | 1.647566 | 1.611262–1.729804 | not-applicable | 1.631195 | 0.986930 (0.880949–1.112655) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/skewed-hot/get` | 30 | 91971.000 | 4340.000 | 142341.500 | 9465.000 | 1.564064 | 1.520088–1.596506 | not-applicable | 1.553154 | 0.986586 (0.864969–1.126720) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/skewed-hot/get-value` | 30 | 89661.000 | 9115.000 | 145311.000 | 9980.500 | 1.651294 | 1.608019–1.759184 | not-applicable | 1.669072 | 0.989238 (0.890841–1.135148) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-miss/random/contains-key` | 30 | 181462.000 | 6945.500 | 312433.500 | 11860.500 | 1.743923 | 1.682229–1.778598 | not-applicable | 1.742669 | 1.014849 (0.879355–1.143890) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-miss/random/get` | 30 | 186372.000 | 6845.000 | 316193.500 | 15055.500 | 1.653240 | 1.624068–1.712157 | not-applicable | 1.641042 | 1.026613 (0.889158–1.143811) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/remove/random` | 30 | 30210.500 | 3050.500 | 46826.000 | 5680.000 | 1.592615 | 1.374314–1.782917 | not-applicable | 1.641499 | 0.991308 (0.886417–1.132640) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/update/random` | 30 | 52120.000 | 3735.000 | 88196.000 | 7935.000 | 1.634553 | 1.579894–1.817587 | not-applicable | 1.622210 | 0.993964 (0.893065–1.142656) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/insert/random` | 30 | 22715.000 | 2124.500 | 34225.000 | 2715.000 | 1.512267 | 1.485745–1.554048 | not-applicable | 1.499223 | 1.002067 (0.890541–1.288790) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/random/contains-key` | 30 | 175092.000 | 13290.000 | 250803.000 | 15626.000 | 1.376725 | 1.346970–1.532948 | not-applicable | 1.419952 | 1.002024 (0.895579–1.125747) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/random/get` | 30 | 169192.000 | 12465.500 | 246777.500 | 16575.000 | 1.476518 | 1.372772–1.558051 | not-applicable | 1.415887 | 1.004717 (0.898392–1.147752) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/random/get-value` | 30 | 183867.000 | 15975.000 | 265593.000 | 22160.500 | 1.394424 | 1.335800–1.544378 | not-applicable | 1.397658 | 1.014893 (0.894878–1.132342) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/sequential/contains-key` | 30 | 125046.500 | 12280.500 | 171242.000 | 16165.000 | 1.339079 | 1.220525–1.475769 | not-applicable | 1.342973 | 1.022690 (0.917908–1.126698) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/sequential/get` | 30 | 123311.500 | 9135.000 | 172597.000 | 12675.500 | 1.377839 | 1.304276–1.509577 | not-applicable | 1.337628 | 1.011832 (0.895962–1.182518) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/sequential/get-value` | 30 | 124391.500 | 7735.500 | 173677.000 | 6310.500 | 1.400502 | 1.373320–1.476979 | not-applicable | 1.380168 | 0.995644 (0.895524–1.179656) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/skewed-hot/contains-key` | 30 | 89181.000 | 9160.000 | 123827.000 | 10956.000 | 1.424261 | 1.331321–1.569944 | not-applicable | 1.421329 | 0.995899 (0.943777–1.100470) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/skewed-hot/get` | 30 | 87321.000 | 9350.000 | 119976.000 | 12450.000 | 1.345674 | 1.273218–1.515014 | not-applicable | 1.376111 | 0.998555 (0.879593–1.146957) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/skewed-hot/get-value` | 30 | 91231.000 | 9080.000 | 122147.000 | 12571.000 | 1.341182 | 1.240773–1.463229 | not-applicable | 1.354869 | 1.008017 (0.894355–1.174960) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-miss/random/contains-key` | 30 | 177431.500 | 13299.500 | 268268.000 | 14485.000 | 1.483461 | 1.446636–1.629956 | not-applicable | 1.474406 | 0.995339 (0.889462–1.145799) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-miss/random/get` | 30 | 174326.500 | 12624.500 | 264238.000 | 14660.500 | 1.504693 | 1.437652–1.608003 | not-applicable | 1.484088 | 1.000657 (0.826706–1.142054) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/remove/random` | 30 | 29030.000 | 3294.500 | 43770.000 | 5295.000 | 1.477283 | 1.444876–1.535982 | not-applicable | 1.464116 | 1.010703 (0.889939–1.138951) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/update/random` | 30 | 51081.000 | 7660.500 | 79361.000 | 6295.000 | 1.499136 | 1.451012–1.895443 | not-applicable | 1.481256 | 0.994117 (0.876701–1.154819) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/insert/random` | 30 | 21505.000 | 1965.000 | 32165.500 | 2420.000 | 1.554736 | 1.531354–1.578528 | not-applicable | 1.551751 | 1.006764 (0.903600–1.135318) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/random/contains-key` | 30 | 165172.000 | 11540.000 | 237342.500 | 13950.000 | 1.377028 | 1.367944–1.526766 | not-applicable | 1.394861 | 0.998432 (0.871196–1.128331) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/random/get` | 30 | 168212.000 | 10830.000 | 243113.000 | 12001.000 | 1.440547 | 1.391042–1.534352 | not-applicable | 1.453682 | 1.009583 (0.911005–1.151602) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/random/get-value` | 30 | 164347.000 | 12090.000 | 242827.000 | 13140.000 | 1.461773 | 1.404538–1.563669 | not-applicable | 1.465373 | 1.007378 (0.896735–1.131811) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/sequential/contains-key` | 30 | 113621.000 | 6270.000 | 155391.000 | 8800.500 | 1.352190 | 1.312584–1.433650 | not-applicable | 1.339912 | 1.006663 (0.886676–1.207808) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/sequential/get` | 30 | 117121.000 | 9915.000 | 154637.000 | 10611.000 | 1.320214 | 1.263029–1.430296 | not-applicable | 1.333997 | 1.005993 (0.888842–1.148419) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/sequential/get-value` | 30 | 113931.000 | 7285.000 | 157511.500 | 7515.000 | 1.417573 | 1.360125–1.462610 | not-applicable | 1.363356 | 1.002003 (0.896130–1.143488) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/skewed-hot/contains-key` | 30 | 86921.000 | 8200.500 | 119806.500 | 13470.000 | 1.379915 | 1.263981–1.488851 | not-applicable | 1.313725 | 1.009482 (0.897657–1.145706) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/skewed-hot/get` | 30 | 92046.000 | 9430.000 | 126327.000 | 12450.500 | 1.396092 | 1.331298–1.582638 | not-applicable | 1.334790 | 1.008665 (0.903136–1.150719) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/skewed-hot/get-value` | 30 | 89331.000 | 8510.500 | 123181.500 | 12140.000 | 1.361540 | 1.295588–1.525651 | not-applicable | 1.384354 | 1.000085 (0.889956–1.113025) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-miss/random/contains-key` | 30 | 168266.500 | 11595.000 | 254192.500 | 11180.000 | 1.511326 | 1.460296–1.606042 | not-applicable | 1.485119 | 1.009758 (0.893189–1.149001) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-miss/random/get` | 30 | 171012.000 | 10525.000 | 263453.000 | 13815.000 | 1.548913 | 1.465161–1.618305 | not-applicable | 1.528941 | 1.006192 (0.897080–1.131814) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/remove/random` | 30 | 26490.500 | 2710.500 | 42275.500 | 4265.500 | 1.600916 | 1.561601–1.617898 | not-applicable | 1.601779 | 1.004325 (0.899854–1.136006) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/update/random` | 30 | 48990.500 | 2209.500 | 74031.000 | 8640.500 | 1.473074 | 1.387125–1.541649 | not-applicable | 1.535121 | 1.017743 (0.864571–1.084849) |
| layout | `btree/layout/set/key-32-bytes/working-set/33911/insert/random` | 30 | 17150.000 | 2900.000 | 32730.500 | 4410.000 | 1.902771 | 1.729316–2.010466 | not-applicable | 1.950265 | 0.992825 (0.775442–1.164093) |
| layout | `btree/layout/set/key-32-bytes/working-set/33911/lookup-hit/random` | 30 | 171007.000 | 8550.000 | 297113.500 | 11450.000 | 1.720927 | 1.670183–1.787482 | not-applicable | 1.667311 | 1.035187 (0.937075–1.158234) |
| layout | `btree/layout/set/key-32-bytes/working-set/33911/lookup-hit/sequential` | 30 | 109451.000 | 8965.000 | 174017.000 | 5210.000 | 1.667762 | 1.584266–1.681907 | not-applicable | 1.655966 | 1.004331 (0.902915–1.133380) |
| layout | `btree/layout/set/key-32-bytes/working-set/33911/lookup-hit/skewed-hot` | 30 | 91276.000 | 6810.000 | 158712.000 | 10366.000 | 1.742916 | 1.660853–1.755106 | not-applicable | 1.645967 | 1.126979 (0.932306–1.189621) |
| layout | `btree/layout/set/key-32-bytes/working-set/33911/lookup-miss/random` | 30 | 192117.000 | 8775.000 | 322393.000 | 14005.000 | 1.668013 | 1.623853–1.725825 | not-applicable | 1.578410 | 1.046791 (0.941397–1.195051) |
| layout | `btree/layout/set/key-32-bytes/working-set/33911/remove/random` | 30 | 28650.000 | 2740.500 | 39065.500 | 7945.000 | 1.405095 | 1.196918–1.725108 | not-applicable | 1.497710 | 0.964190 (0.863491–1.125252) |
| layout | `btree/layout/set/key-32-bytes/working-set/33911/update/random` | 30 | 48736.000 | 4650.000 | 83221.000 | 8180.500 | 1.669524 | 1.571574–1.991352 | not-applicable | 1.640846 | 1.002829 (0.902580–1.114118) |
| layout | `btree/layout/set/key-4-bytes/working-set/33911/insert/random` | 30 | 19195.000 | 2090.000 | 31290.000 | 2890.000 | 1.675155 | 1.632434–1.735537 | not-applicable | 1.666724 | 0.984931 (0.887039–1.162651) |
| layout | `btree/layout/set/key-4-bytes/working-set/33911/lookup-hit/random` | 30 | 163687.000 | 3975.500 | 253573.000 | 15410.500 | 1.497408 | 1.494436–1.518536 | not-applicable | 1.512614 | 1.001186 (0.888162–1.132098) |
| layout | `btree/layout/set/key-4-bytes/working-set/33911/lookup-hit/sequential` | 30 | 116646.000 | 3925.000 | 165752.000 | 6250.000 | 1.401752 | 1.391301–1.414559 | not-applicable | 1.416567 | 1.000244 (0.881411–1.139625) |
| layout | `btree/layout/set/key-4-bytes/working-set/33911/lookup-hit/skewed-hot` | 30 | 97451.000 | 2355.000 | 143997.000 | 9231.000 | 1.481663 | 1.418098–1.497598 | not-applicable | 1.480154 | 1.004778 (0.894039–1.101479) |
| layout | `btree/layout/set/key-4-bytes/working-set/33911/lookup-miss/random` | 30 | 166216.500 | 3695.000 | 267643.000 | 16385.000 | 1.582633 | 1.556336–1.596234 | not-applicable | 1.577999 | 0.985914 (0.874845–1.132151) |
| layout | `btree/layout/set/key-4-bytes/working-set/33911/remove/random` | 30 | 24875.000 | 2399.500 | 40750.500 | 4575.000 | 1.679647 | 1.610989–1.705842 | not-applicable | 1.604084 | 1.022646 (1.002737–1.239932) |
| layout | `btree/layout/set/key-4-bytes/working-set/33911/update/random` | 30 | 46455.500 | 1349.500 | 74256.000 | 2346.000 | 1.603048 | 1.593597–1.607845 | not-applicable | 1.573796 | 1.001892 (0.889467–1.138128) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/insert-ascending/33911` | 30 | 1191117.500 | 8710.000 | 1684323.000 | 27530.500 | 1.510409 | 1.414209–1.613456 | not-applicable | 1.408018 | 1.011371 (0.903734–1.105060) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/insert-random/33911` | 30 | 2081762.500 | 7815.000 | 3485137.500 | 53841.000 | 1.669079 | 1.657448–1.736096 | not-applicable | 1.682871 | 1.006706 (0.991331–1.041416) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/random/insert-ascending/items-33911/queries-4096` | 30 | 177827.000 | 1615.000 | 303853.000 | 7085.000 | 1.710443 | 1.680771–1.722741 | not-applicable | 1.774587 | 0.957619 (0.873381–0.983653) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/random/insert-random/items-33911/queries-4096` | 30 | 175982.000 | 1050.000 | 295928.500 | 7855.000 | 1.681275 | 1.667993–1.702777 | not-applicable | 1.738147 | 0.976210 (0.959617–0.997406) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/sequential/insert-ascending/items-33911/queries-4096` | 30 | 102541.500 | 2430.000 | 182687.000 | 1995.000 | 1.780972 | 1.756325–1.819552 | not-applicable | 1.877510 | 0.960494 (0.879583–0.979486) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/sequential/insert-random/items-33911/queries-4096` | 30 | 100886.000 | 1260.000 | 179242.000 | 4359.500 | 1.752802 | 1.732653–1.790601 | not-applicable | 1.814714 | 0.974494 (0.967632–0.981863) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/skewed-hot/insert-ascending/items-33911/queries-4096` | 30 | 88586.000 | 1630.000 | 144551.000 | 6315.000 | 1.646162 | 1.568293–1.678488 | not-applicable | 1.778247 | 0.859611 (0.804674–0.952182) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/skewed-hot/insert-random/items-33911/queries-4096` | 30 | 89191.000 | 1965.000 | 144067.000 | 6195.500 | 1.581363 | 1.523709–1.650892 | not-applicable | 1.762814 | 0.927312 (0.917606–0.933514) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-miss/ascending/items-33911/queries-4096` | 30 | 117911.500 | 1170.500 | 202097.000 | 2344.500 | 1.699448 | 1.691962–1.728040 | not-applicable | 1.775238 | 0.954194 (0.845233–0.972255) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-miss/random/items-33911/queries-4096` | 30 | 117731.500 | 590.500 | 204402.000 | 1075.000 | 1.732242 | 1.723957–1.741888 | not-applicable | 1.819232 | 0.955785 (0.953129–0.962439) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/remove-random/insert-ascending/33911` | 30 | 1986831.000 | 9114.000 | 3765831.000 | 25604.500 | 1.886556 | 1.881455–1.895827 | not-applicable | 1.899737 | 0.994249 (0.986335–0.997941) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/remove-random/insert-random/33911` | 30 | 1990946.000 | 4720.500 | 3640384.500 | 24339.500 | 1.826493 | 1.810267–1.835181 | not-applicable | 1.809584 | 1.009602 (1.001191–1.011025) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/remove-sequential/insert-ascending/33911` | 30 | 1039316.000 | 9110.000 | 1683353.500 | 18085.500 | 1.622883 | 1.604498–1.636529 | not-applicable | 1.670059 | 0.988016 (0.818500–1.007946) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/remove-sequential/insert-random/33911` | 30 | 1992001.500 | 6130.500 | 3573184.000 | 35780.000 | 1.794578 | 1.788308–1.808212 | not-applicable | 1.794923 | 1.002863 (0.997815–1.008923) |
| standard | `btree/working-set/insert/ascending/33911` | 30 | 956925.000 | 7720.500 | 1376520.000 | 10196.000 | 1.440133 | 1.426014–1.447610 | not-applicable | 1.449381 | 0.931375 (0.854492–0.972710) |
| standard | `btree/working-set/insert/random/33911` | 30 | 1754893.500 | 7674.500 | 2843025.500 | 22140.500 | 1.618687 | 1.601688–1.633532 | not-applicable | 1.607501 | 0.990282 (0.889529–1.018172) |
| standard | `btree/working-set/insert/reverse/33911` | 30 | 583531.500 | 6115.000 | 1227843.000 | 9221.000 | 2.100004 | 2.078670–2.114452 | not-applicable | 2.185186 | 0.874579 (0.823612–0.934247) |
| standard | `btree/working-set/lookup-hit/random/items-33911/queries-4096` | 30 | 165667.000 | 1260.000 | 254733.000 | 2605.500 | 1.532768 | 1.520998–1.551888 | not-applicable | 1.541165 | 0.999042 (0.897565–1.012103) |
| standard | `btree/working-set/lookup-hit/sequential/items-33911/queries-4096` | 30 | 119131.000 | 1324.500 | 163296.500 | 4870.500 | 1.348373 | 1.341944–1.384678 | not-applicable | 1.350495 | 0.999783 (0.905465–1.004956) |
| standard | `btree/working-set/lookup-hit/skewed-hot/items-33911/queries-4096` | 30 | 95151.000 | 915.000 | 139222.000 | 1995.000 | 1.463370 | 1.453932–1.479247 | not-applicable | 1.466214 | 0.987889 (0.902250–1.001978) |
| standard | `btree/working-set/lookup-miss/sequential/items-33911/queries-4096` | 30 | 124421.000 | 889.500 | 175342.000 | 1695.000 | 1.404774 | 1.398174–1.413368 | not-applicable | 1.401156 | 0.977829 (0.848487–0.999316) |
| standard | `btree/working-set/remove-random/33911` | 30 | 2044877.500 | 12086.000 | 3052553.000 | 11585.000 | 1.490843 | 1.487082–1.496122 | not-applicable | 1.504038 | 0.962331 (0.871580–0.978435) |
| standard | `btree/working-set/remove-sequential/33911` | 30 | 486765.000 | 5105.000 | 1284554.000 | 22965.000 | 2.634223 | 2.605102–2.668797 | not-applicable | 2.658985 | 0.865040 (0.807880–0.907410) |

复现：`python3 scripts/bench-tree.py --tree btree --baseline-commit 4180fc25da6335509f88753b672670d7f1de8636 --working-set small --part all --seed 0x4a6f792120261209`。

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
