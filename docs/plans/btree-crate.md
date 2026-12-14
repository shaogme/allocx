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

本次记录日期：2026-12-14。树 `btree`，模式 `small`，group `all`，LLC 33,554,432 bytes，seed `0x4a6f792120261209`，CPU affinity `0`。运行方式：six interleaved baseline/candidate rounds。CPU `AMD Ryzen 9 7950X 16-Core Processor`；Rust `1.100.1`；Cargo `cargo 1.100.1 (3acc79c0c 2026-11-05)`；target `x86_64-unknown-linux-gnu`；kernel `Linux 7.3.8-xanmod1`；allocator `System; allocx reports Release default helper and prefix-only System.realloc override with helper fallback for other ranges; std same-capability growth uses GlobalAlloc allocate/copy/deallocate; std native reference uses System.realloc`；optimization `profile=bench;opt-level=3 (Cargo default);debug-assertions=false (Cargo default);codegen-units=default;lto=false (Cargo default);RUSTFLAGS=unset`。所选 allocx tree workload 与标准库逐项配对；正式 timing diagnostics 为 `disabled`。

本次记录 `not-applicable`。small 工作集的 gate 固定为 `not-applicable`。full 工作集的性能条件为 `not-applicable`；整体验收为 `not-applicable`，因为空间成本与独立安全验收不由本 driver 判定。单组运行与 small 运行不产生 gate 结论。

Candidate source fingerprint `82cc9cb0a269a0ef6a0132a57cef06b9a8ec4a2fc002cc1c7df669666ade4ecf`；baseline source fingerprint `82cc9cb0a269a0ef6a0132a57cef06b9a8ec4a2fc002cc1c7df669666ade4ecf`；benchmark fingerprint `5cf5172800b59a87b84a4084fd1aa48bd5a24b003cd73e448ce376ddbb241c8e`；measurement fingerprint `19dfc12b236c7d028f1344e6710792e700b248b35476be8500654ec7978157b4`。基线提交：`807c2a8c8c8463a138dd9f97379225d961c55db2`。原始日志、预检 profile、冻结 workload plan 和 JSON 摘要保存在 `/tmp/allocx-tree-20261214T125512Z`。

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
| standard | `btree-api/map/clear/33911` | 30 | 228893.500 | 385.500 | 46227.000 | 815.000 | 0.201759 | 0.199088–0.203571 | not-applicable | 0.196326 | 1.017521 (1.006603–1.027984) |
| standard | `btree-api/map/clone/33911` | 30 | 54887.000 | 680.000 | 57287.000 | 285.000 | 1.049754 | 1.036029–1.054987 | not-applicable | 1.028935 | 1.011499 (1.008813–1.012218) |
| standard | `btree-api/map/get-mut/33911` | 30 | 678895.000 | 3990.000 | 580126.500 | 2235.000 | 0.855015 | 0.850412–0.858317 | not-applicable | 0.854801 | 1.001270 (0.993438–1.006591) |
| standard | `btree-api/map/iterate-interleaved-ends/33911` | 30 | 36851.000 | 150.500 | 32741.000 | 125.000 | 0.889512 | 0.887348–0.893091 | not-applicable | 0.883690 | 1.007563 (1.005830–1.014183) |
| standard | `btree-api/map/iterate-nth-back/33911` | 30 | 17782.500 | 47.333 | 4215.000 | 28.500 | 0.236196 | 0.234936–0.237503 | not-applicable | 0.235996 | 1.005214 (1.000385–1.007645) |
| standard | `btree-api/map/iterate-nth/33911` | 30 | 10197.000 | 79.833 | 4536.834 | 35.334 | 0.446500 | 0.444012–0.448144 | not-applicable | 0.439115 | 1.021570 (1.008591–1.030429) |
| standard | `btree-api/map/iterate/33911` | 30 | 20300.000 | 90.000 | 30716.000 | 245.500 | 1.511771 | 1.506982–1.516550 | not-applicable | 1.511874 | 1.002436 (0.999983–1.007993) |
| standard | `btree-api/map/pop-first/33911` | 30 | 505133.000 | 2440.000 | 367553.000 | 9039.500 | 0.733982 | 0.719473–0.742745 | not-applicable | 0.707513 | 1.029121 (1.020740–1.076069) |
| standard | `btree-api/map/pop-last/33911` | 30 | 522424.500 | 4335.500 | 300126.000 | 2755.000 | 0.569386 | 0.559079–0.581331 | not-applicable | 0.574855 | 1.008844 (1.002258–1.015388) |
| standard | `btree-api/map/range-hit/33911` | 30 | 16295.500 | 35.500 | 13645.500 | 110.000 | 0.835561 | 0.833950–0.839285 | not-applicable | 0.834215 | 1.005504 (0.998493–1.008881) |
| standard | `btree-api/map/range-miss/33911` | 30 | 41.364 | 2.177 | 100.974 | 2.780 | 2.418639 | 2.315491–3.182125 | not-applicable | 2.611413 | 0.979174 (0.969246–1.138184) |
| standard | `btree-api/map/range-nth-back/33911` | 30 | 8289.000 | 11.125 | 2498.750 | 30.000 | 0.299980 | 0.296876–0.302752 | not-applicable | 0.305888 | 0.983769 (0.977731–0.986638) |
| standard | `btree-api/map/range-nth/33911` | 30 | 6154.000 | 18.875 | 2560.000 | 37.625 | 0.413440 | 0.411219–0.417924 | not-applicable | 0.404786 | 1.014928 (1.001559–1.029120) |
| standard | `btree-api/set/iterate-interleaved-ends/33911` | 30 | 22441.000 | 80.000 | 32041.000 | 60.500 | 1.427843 | 1.422722–1.430885 | not-applicable | 1.428904 | 1.000939 (0.999203–1.002814) |
| standard | `btree-api/set/iterate-nth-back/33911` | 30 | 12250.333 | 40.000 | 3782.000 | 48.167 | 0.307725 | 0.305239–0.312274 | not-applicable | 0.312701 | 0.996531 (0.990649–1.000881) |
| standard | `btree-api/set/iterate-nth/33911` | 30 | 15014.000 | 93.333 | 3951.667 | 76.833 | 0.264045 | 0.261826–0.270480 | not-applicable | 0.262519 | 1.015074 (0.974244–1.026602) |
| standard | `btree-api/set/iterate/33911` | 30 | 30236.000 | 100.000 | 30081.000 | 90.000 | 0.994058 | 0.992254–0.997355 | not-applicable | 0.999503 | 0.997317 (0.988619–0.999172) |
| standard | `btree-api/set/pop-first/33911` | 30 | 404730.000 | 7340.000 | 245074.000 | 3725.500 | 0.597034 | 0.589897–0.613914 | not-applicable | 0.608074 | 1.013692 (1.001697–1.019691) |
| standard | `btree-api/set/pop-last/33911` | 30 | 394345.000 | 3795.500 | 225493.500 | 1070.000 | 0.572189 | 0.568759–0.575497 | not-applicable | 0.570848 | 0.997654 (0.982377–1.003610) |
| standard | `btree-api/set/range-hit/33911` | 30 | 15900.000 | 64.000 | 12280.000 | 75.000 | 0.773314 | 0.770954–0.775054 | not-applicable | 0.775872 | 0.997966 (0.992022–1.002517) |
| standard | `btree-api/set/range-miss/33911` | 30 | 38.773 | 0.902 | 84.186 | 2.132 | 2.186557 | 2.132336–2.523709 | not-applicable | 2.906338 | 0.992505 (0.950560–1.109005) |
| standard | `btree-api/set/range-nth-back/33911` | 30 | 6998.875 | 13.375 | 2242.500 | 18.875 | 0.319295 | 0.317806–0.322592 | not-applicable | 0.321235 | 0.993872 (0.988932–0.998039) |
| standard | `btree-api/set/range-nth/33911` | 30 | 8008.875 | 18.750 | 2333.875 | 22.500 | 0.290814 | 0.289104–0.293456 | not-applicable | 0.293172 | 0.988826 (0.983006–1.008993) |
| standard | `btree-set/working-set/insert/ascending/33911` | 30 | 1007606.500 | 52246.500 | 811626.000 | 2875.500 | 0.811772 | 0.783639–0.857611 | not-applicable | 0.801063 | 0.996740 (0.993945–0.998103) |
| standard | `btree-set/working-set/insert/random/33911` | 30 | 1649526.000 | 11280.000 | 2205112.500 | 6156.000 | 1.340896 | 1.330444–1.348216 | not-applicable | 1.330737 | 1.002769 (0.999300–1.005648) |
| standard | `btree-set/working-set/insert/reverse/33911` | 30 | 578031.000 | 5580.500 | 607222.000 | 5120.000 | 1.046346 | 1.038877–1.059365 | not-applicable | 1.038404 | 1.001548 (0.994861–1.009080) |
| standard | `btree-set/working-set/lookup-hit/random/items-33911/queries-4096` | 30 | 158626.000 | 1425.000 | 122004.000 | 3901.000 | 0.748013 | 0.655216–0.776566 | not-applicable | 0.771272 | 0.966918 (0.964119–0.970570) |
| standard | `btree-set/working-set/lookup-hit/sequential/items-33911/queries-4096` | 30 | 116890.000 | 856.000 | 81743.000 | 1330.000 | 0.693376 | 0.689332–0.703009 | not-applicable | 0.707083 | 0.991703 (0.987697–0.993615) |
| standard | `btree-set/working-set/lookup-hit/skewed-hot/items-33911/queries-4096` | 30 | 91693.500 | 3980.500 | 94673.500 | 7440.500 | 1.011777 | 0.990389–1.057458 | not-applicable | 1.015793 | 0.995892 (0.991071–1.002220) |
| standard | `btree-set/working-set/lookup-miss/sequential/items-33911/queries-4096` | 30 | 116139.000 | 895.500 | 80768.000 | 540.000 | 0.695404 | 0.692009–0.698838 | not-applicable | 0.698309 | 1.005571 (1.004038–1.006486) |
| standard | `btree-set/working-set/remove-random/33911` | 30 | 1599453.500 | 16115.000 | 2358273.000 | 8218.500 | 1.474412 | 1.460810–1.484842 | not-applicable | 1.471475 | 1.000859 (0.997622–1.005107) |
| standard | `btree-set/working-set/remove-sequential/33911` | 30 | 423561.000 | 18915.500 | 533989.500 | 7865.500 | 1.299822 | 1.229049–1.307213 | not-applicable | 1.292947 | 0.993096 (0.962596–1.003942) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/insert-ascending/33911` | 30 | 6510746.500 | 8120.500 | 2965516.000 | 8155.500 | 0.454784 | 0.454344–0.455446 | not-applicable | 0.454317 | 0.999918 (0.998325–1.001971) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/insert-random/33911` | 30 | 4890545.000 | 18665.000 | 3906005.000 | 10770.000 | 0.799320 | 0.796866–0.801972 | not-applicable | 0.798378 | 1.001467 (0.999134–1.004204) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/random/insert-ascending/items-33911/queries-4096` | 30 | 554305.500 | 5590.000 | 350853.000 | 8750.500 | 0.617754 | 0.614229–0.642888 | not-applicable | 0.625158 | 0.996902 (0.992811–1.001894) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/random/insert-random/items-33911/queries-4096` | 30 | 563576.000 | 5995.000 | 358733.500 | 5144.500 | 0.629409 | 0.623463–0.646993 | not-applicable | 0.630856 | 1.003845 (0.998303–1.011495) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/sequential/insert-ascending/items-33911/queries-4096` | 30 | 520609.000 | 7505.000 | 332053.000 | 6064.500 | 0.633139 | 0.624012–0.638956 | not-applicable | 0.637823 | 0.994794 (0.991934–0.997906) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/sequential/insert-random/items-33911/queries-4096` | 30 | 524004.500 | 4259.500 | 339447.500 | 6730.500 | 0.647575 | 0.631846–0.657909 | not-applicable | 0.642734 | 0.998959 (0.995134–1.003283) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/skewed-hot/insert-ascending/items-33911/queries-4096` | 30 | 327822.000 | 5421.000 | 312971.000 | 435.000 | 0.952711 | 0.940130–0.963449 | not-applicable | 0.955220 | 0.999806 (0.999423–1.000208) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/skewed-hot/insert-random/items-33911/queries-4096` | 30 | 337237.500 | 3455.500 | 339762.500 | 555.000 | 1.007594 | 1.004632–1.011460 | not-applicable | 1.007982 | 1.001704 (0.998393–1.006512) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-miss/ascending/items-33911/queries-4096` | 30 | 540834.500 | 6750.000 | 350502.500 | 9090.500 | 0.646006 | 0.636402–0.659117 | not-applicable | 0.650574 | 0.994712 (0.983250–0.996897) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-miss/random/items-33911/queries-4096` | 30 | 541015.000 | 4980.000 | 359563.000 | 8540.000 | 0.655912 | 0.647115–0.668687 | not-applicable | 0.661248 | 0.999692 (0.998483–1.003390) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/remove-random/insert-ascending/33911` | 30 | 4881864.000 | 10167.500 | 4010047.000 | 10629.500 | 0.822055 | 0.820150–0.823961 | not-applicable | 0.822763 | 0.998495 (0.995370–1.001448) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/remove-random/insert-random/33911` | 30 | 4887561.000 | 8462.500 | 3896622.500 | 12680.500 | 0.798014 | 0.795041–0.799375 | not-applicable | 0.797242 | 0.996002 (0.993981–1.000665) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/remove-sequential/insert-ascending/33911` | 30 | 1538237.000 | 14220.000 | 3475884.000 | 27331.000 | 2.251235 | 2.214830–2.272939 | not-applicable | 2.217641 | 1.000993 (0.997793–1.009820) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/remove-sequential/insert-random/33911` | 30 | 4884640.000 | 10570.000 | 3862003.000 | 9678.500 | 0.791616 | 0.788412–0.793187 | not-applicable | 0.790898 | 0.997793 (0.995931–0.998932) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/insert/random` | 30 | 22236.000 | 1085.000 | 25801.000 | 2390.000 | 1.208967 | 1.095513–1.236617 | not-applicable | 1.176506 | 1.019436 (1.012774–1.032584) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/random/contains-key` | 30 | 159191.000 | 3460.000 | 168545.500 | 9365.500 | 0.991112 | 0.962542–1.046750 | not-applicable | 1.024115 | 1.005886 (0.984642–1.010194) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/random/get` | 30 | 162801.000 | 3085.000 | 163555.500 | 11671.500 | 0.949240 | 0.927496–1.049221 | not-applicable | 0.954668 | 0.996505 (0.975659–1.000801) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/random/get-value` | 30 | 171971.500 | 4995.500 | 186361.500 | 12005.000 | 1.043141 | 1.021130–1.077490 | not-applicable | 1.037948 | 0.990686 (0.978708–1.000778) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/sequential/contains-key` | 30 | 101759.000 | 4104.500 | 116714.000 | 2375.500 | 1.151626 | 1.107848–1.171375 | not-applicable | 1.203602 | 0.989052 (0.982888–0.994671) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/sequential/get` | 30 | 105193.500 | 3500.500 | 115204.500 | 2230.500 | 1.080293 | 1.052765–1.105395 | not-applicable | 1.107309 | 0.988467 (0.982280–1.001796) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/sequential/get-value` | 30 | 110184.000 | 2830.000 | 126005.000 | 1409.000 | 1.153364 | 1.132252–1.179979 | not-applicable | 1.171049 | 0.989485 (0.986390–0.994644) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/skewed-hot/contains-key` | 30 | 78422.500 | 5035.500 | 117479.000 | 6360.000 | 1.480219 | 1.378751–1.542877 | not-applicable | 1.448115 | 1.002439 (0.998981–1.006309) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/skewed-hot/get` | 30 | 76278.000 | 2525.500 | 121599.500 | 4834.500 | 1.458061 | 1.430496–1.599809 | not-applicable | 1.454331 | 1.011464 (1.003459–1.021129) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/skewed-hot/get-value` | 30 | 79758.000 | 2495.000 | 125569.500 | 8685.500 | 1.499076 | 1.450650–1.653630 | not-applicable | 1.481876 | 1.007353 (0.999196–1.025162) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-miss/random/contains-key` | 30 | 175756.500 | 3180.000 | 137330.000 | 4780.000 | 0.752369 | 0.741638–0.790826 | not-applicable | 0.761818 | 0.997246 (0.977118–1.003338) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-miss/random/get` | 30 | 182066.000 | 3025.000 | 136685.000 | 2790.500 | 0.728701 | 0.719759–0.760824 | not-applicable | 0.730896 | 0.999180 (0.974333–1.007152) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/remove/random` | 30 | 28911.000 | 1975.000 | 35336.500 | 6505.500 | 1.268871 | 0.945231–1.363321 | not-applicable | 1.279532 | 0.998653 (0.985171–1.021291) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/update/random` | 30 | 54977.000 | 4080.500 | 74542.500 | 3570.500 | 1.335385 | 1.255333–1.551215 | not-applicable | 1.327257 | 1.005570 (1.000237–1.019279) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/insert/random` | 30 | 21215.000 | 1374.000 | 23761.000 | 1910.000 | 1.131706 | 0.997712–1.195944 | not-applicable | 1.004819 | 1.007843 (0.996610–1.019550) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/random/contains-key` | 30 | 150886.000 | 4394.500 | 169976.000 | 6631.000 | 1.063274 | 1.017005–1.118244 | not-applicable | 1.069014 | 1.004772 (1.002264–1.010520) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/random/get` | 30 | 154675.500 | 4410.500 | 168061.500 | 6669.500 | 1.003009 | 0.973161–1.059787 | not-applicable | 0.983293 | 1.005576 (1.003089–1.010061) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/random/get-value` | 30 | 148995.500 | 3160.000 | 178296.000 | 9790.000 | 1.137222 | 1.085085–1.189532 | not-applicable | 1.106812 | 1.008724 (1.003935–1.013502) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/sequential/contains-key` | 30 | 94288.500 | 1970.500 | 111579.000 | 1605.000 | 1.174269 | 1.155758–1.205642 | not-applicable | 1.187524 | 1.004760 (1.001566–1.009461) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/sequential/get` | 30 | 97299.000 | 3450.000 | 109089.000 | 1530.500 | 1.122285 | 1.097317–1.141430 | not-applicable | 1.116017 | 1.008006 (1.002289–1.013895) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/sequential/get-value` | 30 | 92348.000 | 2695.500 | 105604.000 | 1500.000 | 1.151132 | 1.123714–1.177435 | not-applicable | 1.145309 | 1.006785 (0.998159–1.008866) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/skewed-hot/contains-key` | 30 | 75377.500 | 2235.500 | 116149.500 | 6725.000 | 1.463721 | 1.415898–1.596393 | not-applicable | 1.571647 | 1.000518 (0.996651–1.003577) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/skewed-hot/get` | 30 | 76842.500 | 2745.500 | 119999.500 | 2115.500 | 1.417448 | 1.365000–1.578053 | not-applicable | 1.468449 | 0.997755 (0.994487–1.001285) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/skewed-hot/get-value` | 30 | 72993.000 | 2205.500 | 118379.000 | 7700.500 | 1.539479 | 1.495588–1.694416 | not-applicable | 1.600077 | 0.999124 (0.994036–1.002007) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-miss/random/contains-key` | 30 | 168271.500 | 3090.500 | 134330.000 | 2860.000 | 0.787324 | 0.781894–0.815747 | not-applicable | 0.795382 | 1.000002 (0.996728–1.006317) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-miss/random/get` | 30 | 171656.500 | 1685.000 | 134075.000 | 2850.000 | 0.767529 | 0.762108–0.795555 | not-applicable | 0.758144 | 0.995922 (0.994175–0.997450) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/remove/random` | 30 | 27381.000 | 1350.000 | 36036.500 | 4910.000 | 1.353668 | 1.142580–1.437909 | not-applicable | 1.378539 | 1.020114 (0.965689–1.044100) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/update/random` | 30 | 54537.000 | 3055.500 | 67992.500 | 4825.500 | 1.238284 | 1.136753–1.416823 | not-applicable | 1.251809 | 0.997458 (0.990832–1.000409) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/insert/random` | 30 | 20851.000 | 1115.000 | 24716.000 | 1305.000 | 1.195938 | 1.183506–1.204259 | not-applicable | 1.189941 | 1.010772 (1.003785–1.013986) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/random/contains-key` | 30 | 143955.500 | 3490.000 | 119179.500 | 11660.500 | 0.770050 | 0.743910–0.906492 | not-applicable | 0.766035 | 0.999537 (0.994541–1.003538) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/random/get` | 30 | 141535.000 | 2925.000 | 122649.000 | 9220.000 | 0.789960 | 0.762974–0.925639 | not-applicable | 0.794942 | 0.999603 (0.992785–1.007427) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/random/get-value` | 30 | 155376.000 | 6675.000 | 136830.500 | 12499.500 | 0.813501 | 0.783699–0.974185 | not-applicable | 0.817302 | 0.998639 (0.995726–1.001443) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/sequential/contains-key` | 30 | 102234.000 | 3950.000 | 83463.000 | 5010.000 | 0.807300 | 0.763030–0.865327 | not-applicable | 0.812520 | 0.994914 (0.986932–0.999663) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/sequential/get` | 30 | 101434.000 | 5285.500 | 87803.500 | 6385.000 | 0.808613 | 0.788366–0.854419 | not-applicable | 0.803032 | 1.010011 (1.003192–1.012212) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/sequential/get-value` | 30 | 106344.000 | 4250.000 | 100774.000 | 1645.000 | 0.945980 | 0.922003–0.962216 | not-applicable | 0.958830 | 1.007092 (0.995431–1.010847) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/skewed-hot/contains-key` | 30 | 57617.500 | 9085.000 | 94444.000 | 6030.500 | 1.612148 | 1.532040–1.795105 | not-applicable | 1.617349 | 0.996660 (0.992584–1.000854) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/skewed-hot/get` | 30 | 57052.000 | 10715.500 | 98278.500 | 5740.500 | 1.734976 | 1.493910–1.853945 | not-applicable | 1.692832 | 1.002395 (0.997020–1.004993) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/skewed-hot/get-value` | 30 | 60472.000 | 9815.000 | 100129.000 | 5040.500 | 1.601566 | 1.505612–1.835532 | not-applicable | 1.685303 | 0.997342 (0.996242–0.999370) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-miss/random/contains-key` | 30 | 147401.000 | 4875.500 | 93529.000 | 4471.000 | 0.607853 | 0.585253–0.655298 | not-applicable | 0.608252 | 0.995678 (0.993078–0.998691) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-miss/random/get` | 30 | 145075.000 | 4309.500 | 93623.000 | 1635.500 | 0.615243 | 0.606310–0.655642 | not-applicable | 0.622035 | 0.993997 (0.990568–0.995741) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/remove/random` | 30 | 28291.500 | 1905.000 | 33226.500 | 2775.500 | 1.203634 | 1.097165–1.244052 | not-applicable | 1.225891 | 0.993236 (0.988467–1.008935) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/update/random` | 30 | 50112.000 | 6170.000 | 62187.000 | 3035.500 | 1.186041 | 1.143182–1.540261 | not-applicable | 1.188893 | 1.002835 (0.999327–1.009643) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/insert/random` | 30 | 20065.500 | 1400.000 | 23776.000 | 1445.000 | 1.184245 | 1.176289–1.202559 | not-applicable | 1.202342 | 0.993544 (0.986589–1.004707) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/random/contains-key` | 30 | 136595.000 | 3350.000 | 115529.000 | 10745.500 | 0.774812 | 0.760257–0.913930 | not-applicable | 0.773471 | 1.001701 (0.999042–1.004999) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/random/get` | 30 | 137375.000 | 3420.000 | 113069.000 | 10140.000 | 0.766348 | 0.757848–0.877243 | not-applicable | 0.764862 | 1.000532 (0.997917–1.005269) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/random/get-value` | 30 | 135944.500 | 3440.000 | 116074.000 | 10460.000 | 0.790797 | 0.780125–0.922074 | not-applicable | 0.806084 | 1.001419 (0.996261–1.004150) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/sequential/contains-key` | 30 | 97189.000 | 4495.000 | 77848.000 | 2300.000 | 0.795296 | 0.775017–0.813839 | not-applicable | 0.798461 | 0.996879 (0.989250–1.000862) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/sequential/get` | 30 | 93763.500 | 4574.500 | 76257.500 | 2635.000 | 0.801685 | 0.777996–0.823886 | not-applicable | 0.802685 | 0.997818 (0.995866–1.000054) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/sequential/get-value` | 30 | 95279.000 | 4935.000 | 76343.000 | 1630.500 | 0.797527 | 0.774931–0.828023 | not-applicable | 0.805890 | 1.000626 (0.997925–1.002413) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/skewed-hot/contains-key` | 30 | 57857.500 | 8520.500 | 92653.000 | 5705.000 | 1.636475 | 1.503627–1.762543 | not-applicable | 1.591284 | 0.999373 (0.996092–1.002165) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/skewed-hot/get` | 30 | 54757.000 | 9750.000 | 90753.500 | 5835.000 | 1.693888 | 1.531660–1.827718 | not-applicable | 1.692708 | 1.001713 (0.999640–1.003597) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/skewed-hot/get-value` | 30 | 57402.000 | 9650.500 | 96688.000 | 7670.500 | 1.621983 | 1.521466–1.853862 | not-applicable | 1.632441 | 1.001854 (0.999312–1.004603) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-miss/random/contains-key` | 30 | 141810.500 | 2295.500 | 87488.000 | 1905.000 | 0.610617 | 0.600445–0.629270 | not-applicable | 0.608780 | 1.000000 (0.996179–1.000935) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-miss/random/get` | 30 | 145905.500 | 5150.500 | 89458.000 | 2295.000 | 0.604402 | 0.589414–0.613749 | not-applicable | 0.604277 | 1.001749 (1.000045–1.005315) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/remove/random` | 30 | 25156.000 | 1279.500 | 31101.000 | 2340.500 | 1.229648 | 1.211856–1.253788 | not-applicable | 1.232448 | 0.999257 (0.997065–1.007470) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/update/random` | 30 | 49092.000 | 610.000 | 60027.000 | 1234.500 | 1.222843 | 1.206147–1.237023 | not-applicable | 1.224124 | 0.997361 (0.994553–1.001066) |
| layout | `btree/layout/set/key-32-bytes/working-set/33911/insert/random` | 30 | 15075.000 | 2060.000 | 21220.500 | 2754.500 | 1.424518 | 1.330542–1.481102 | not-applicable | 1.382433 | 1.010775 (0.916468–1.066019) |
| layout | `btree/layout/set/key-32-bytes/working-set/33911/lookup-hit/random` | 30 | 153010.000 | 3965.500 | 169686.000 | 8681.000 | 1.013637 | 0.984231–1.152595 | not-applicable | 1.016375 | 0.998608 (0.993672–1.002815) |
| layout | `btree/layout/set/key-32-bytes/working-set/33911/lookup-hit/sequential` | 30 | 98918.500 | 4320.500 | 110269.500 | 879.500 | 1.108921 | 1.089220–1.141283 | not-applicable | 1.137761 | 0.999949 (0.994136–1.005973) |
| layout | `btree/layout/set/key-32-bytes/working-set/33911/lookup-hit/skewed-hot` | 30 | 74077.000 | 2965.500 | 121040.000 | 3845.000 | 1.518352 | 1.479764–1.613468 | not-applicable | 1.508293 | 1.002408 (1.001025–1.004879) |
| layout | `btree/layout/set/key-32-bytes/working-set/33911/lookup-miss/random` | 30 | 176281.000 | 6755.500 | 136195.000 | 3540.000 | 0.753916 | 0.740805–0.765155 | not-applicable | 0.754607 | 0.999113 (0.996044–1.001717) |
| layout | `btree/layout/set/key-32-bytes/working-set/33911/remove/random` | 30 | 24861.000 | 2195.000 | 29206.000 | 5690.000 | 1.357318 | 0.924242–1.425232 | not-applicable | 1.281140 | 1.012752 (0.994740–1.032806) |
| layout | `btree/layout/set/key-32-bytes/working-set/33911/update/random` | 30 | 46377.000 | 4235.000 | 62377.500 | 5230.000 | 1.342427 | 1.205355–1.606721 | not-applicable | 1.235275 | 1.011200 (1.001180–1.039054) |
| layout | `btree/layout/set/key-4-bytes/working-set/33911/insert/random` | 30 | 18630.500 | 1470.500 | 22851.000 | 1390.000 | 1.191195 | 1.171918–1.209794 | not-applicable | 1.188384 | 1.002132 (0.994740–1.016075) |
| layout | `btree/layout/set/key-4-bytes/working-set/33911/lookup-hit/random` | 30 | 157991.000 | 3330.500 | 120214.000 | 3140.500 | 0.756878 | 0.661129–0.772429 | not-applicable | 0.744018 | 0.999253 (0.994086–1.003927) |
| layout | `btree/layout/set/key-4-bytes/working-set/33911/lookup-hit/sequential` | 30 | 113144.500 | 1875.000 | 75983.000 | 2850.500 | 0.669090 | 0.653676–0.682800 | not-applicable | 0.668322 | 1.000897 (0.997328–1.004135) |
| layout | `btree/layout/set/key-4-bytes/working-set/33911/lookup-hit/skewed-hot` | 30 | 88698.000 | 3245.000 | 103004.000 | 1350.000 | 1.078843 | 1.047432–1.140325 | not-applicable | 1.042463 | 1.010446 (0.998829–1.017094) |
| layout | `btree/layout/set/key-4-bytes/working-set/33911/lookup-miss/random` | 30 | 157891.000 | 1546.000 | 85173.000 | 894.500 | 0.534784 | 0.523820–0.540940 | not-applicable | 0.534859 | 0.997737 (0.994042–0.999238) |
| layout | `btree/layout/set/key-4-bytes/working-set/33911/remove/random` | 30 | 23156.000 | 1370.000 | 28791.000 | 2960.000 | 1.267446 | 1.227560–1.341233 | not-applicable | 0.934896 | 1.341508 (1.042403–1.495316) |
| layout | `btree/layout/set/key-4-bytes/working-set/33911/update/random` | 30 | 45607.000 | 800.500 | 58427.000 | 1210.000 | 1.277012 | 1.270987–1.281833 | not-applicable | 1.276704 | 0.994788 (0.991498–1.006374) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/insert-ascending/33911` | 30 | 1109246.000 | 15110.000 | 1114855.500 | 3036.000 | 1.003219 | 0.994563–1.007827 | not-applicable | 1.020007 | 0.979511 (0.975462–0.986573) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/insert-random/33911` | 30 | 2057116.000 | 15421.500 | 2995515.500 | 20825.000 | 1.460539 | 1.444847–1.465468 | not-applicable | 1.463809 | 0.992396 (0.980197–0.997673) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/random/insert-ascending/items-33911/queries-4096` | 30 | 177136.500 | 3670.500 | 173247.000 | 11650.500 | 0.960916 | 0.914000–1.039385 | not-applicable | 1.003665 | 1.012082 (0.996201–1.016740) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/random/insert-random/items-33911/queries-4096` | 30 | 174776.000 | 1775.000 | 197052.500 | 14885.500 | 1.119501 | 1.037656–1.200723 | not-applicable | 1.105014 | 0.996136 (0.991369–1.000233) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/sequential/insert-ascending/items-33911/queries-4096` | 30 | 103903.500 | 1390.000 | 116490.000 | 1064.000 | 1.117125 | 1.096050–1.131953 | not-applicable | 1.084553 | 0.992966 (0.988395–0.997667) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/sequential/insert-random/items-33911/queries-4096` | 30 | 104339.000 | 2425.000 | 160616.000 | 8430.000 | 1.478178 | 1.319695–1.559130 | not-applicable | 1.421716 | 0.993484 (0.986489–0.999346) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/skewed-hot/insert-ascending/items-33911/queries-4096` | 30 | 90543.000 | 3650.000 | 116004.500 | 8355.500 | 1.254132 | 1.227443–1.344386 | not-applicable | 1.322848 | 1.003942 (0.994790–1.006492) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/skewed-hot/insert-random/items-33911/queries-4096` | 30 | 93289.000 | 3035.000 | 140344.500 | 8529.500 | 1.505423 | 1.470763–1.568280 | not-applicable | 1.520696 | 0.990744 (0.987905–0.996995) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-miss/ascending/items-33911/queries-4096` | 30 | 118935.000 | 1435.000 | 112209.500 | 405.500 | 0.945983 | 0.940703–0.954202 | not-applicable | 0.952646 | 0.996841 (0.992771–1.001293) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-miss/random/items-33911/queries-4096` | 30 | 119454.500 | 1700.000 | 147461.000 | 7580.000 | 1.185028 | 1.119700–1.248137 | not-applicable | 1.222169 | 0.998783 (0.995332–1.002289) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/remove-random/insert-ascending/33911` | 30 | 1980483.000 | 8670.000 | 3297527.000 | 36821.000 | 1.658279 | 1.646012–1.674294 | not-applicable | 1.645174 | 0.998622 (0.995729–1.012269) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/remove-random/insert-random/33911` | 30 | 1971658.000 | 8095.500 | 3123255.000 | 11742.000 | 1.584314 | 1.575007–1.590718 | not-applicable | 1.562549 | 1.002039 (0.999170–1.012339) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/remove-sequential/insert-ascending/33911` | 30 | 1036908.000 | 8385.500 | 1126466.500 | 7505.500 | 1.084203 | 1.079712–1.100370 | not-applicable | 1.092196 | 0.994357 (0.961848–1.006789) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/remove-sequential/insert-random/33911` | 30 | 1985408.000 | 7265.000 | 3071248.000 | 27264.500 | 1.549696 | 1.536539–1.559140 | not-applicable | 1.545811 | 0.998566 (0.995569–1.001462) |
| standard | `btree/working-set/insert/ascending/33911` | 30 | 957800.500 | 4201.000 | 875722.000 | 5460.000 | 0.916056 | 0.911481–0.920843 | not-applicable | 0.911513 | 1.004379 (0.995644–1.009898) |
| standard | `btree/working-set/insert/random/33911` | 30 | 1761505.500 | 9660.000 | 2352853.000 | 16266.000 | 1.334511 | 1.328025–1.341361 | not-applicable | 1.337068 | 1.002521 (0.996135–1.007029) |
| standard | `btree/working-set/insert/reverse/33911` | 30 | 598086.500 | 6695.000 | 645944.000 | 7150.000 | 1.084075 | 1.069813–1.097144 | not-applicable | 1.099583 | 0.996311 (0.985339–1.006091) |
| standard | `btree/working-set/lookup-hit/random/items-33911/queries-4096` | 30 | 160301.000 | 2485.500 | 126249.500 | 4069.500 | 0.762336 | 0.663962–0.799999 | not-applicable | 0.779142 | 1.015549 (1.001816–1.018842) |
| standard | `btree/working-set/lookup-hit/sequential/items-33911/queries-4096` | 30 | 114399.000 | 2049.500 | 81468.000 | 1885.500 | 0.713316 | 0.691529–0.725530 | not-applicable | 0.703777 | 1.007044 (0.995566–1.017449) |
| standard | `btree/working-set/lookup-hit/skewed-hot/items-33911/queries-4096` | 30 | 88413.000 | 3115.000 | 100994.000 | 7705.500 | 1.065240 | 1.025399–1.152975 | not-applicable | 1.074694 | 1.003937 (1.002226–1.007162) |
| standard | `btree/working-set/lookup-miss/sequential/items-33911/queries-4096` | 30 | 118109.500 | 1595.000 | 79313.000 | 1250.500 | 0.672965 | 0.667940–0.679036 | not-applicable | 0.663292 | 1.009556 (1.008480–1.011302) |
| standard | `btree/working-set/remove-random/33911` | 30 | 1996465.000 | 5429.000 | 2523811.000 | 10550.500 | 1.262938 | 1.260229–1.265493 | not-applicable | 1.260893 | 0.999581 (0.994162–1.004477) |
| standard | `btree/working-set/remove-sequential/33911` | 30 | 472442.500 | 3034.500 | 628383.500 | 6310.500 | 1.329386 | 1.323723–1.339465 | not-applicable | 1.318307 | 1.000647 (0.931886–1.023802) |

复现：`python3 scripts/bench-tree.py --tree btree --baseline-commit 807c2a8c8c8463a138dd9f97379225d961c55db2 --working-set small --part all --seed 0x4a6f792120261209`。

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
