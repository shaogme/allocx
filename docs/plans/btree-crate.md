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

Candidate source fingerprint `3584b306f08473473ca2d86fe49fe9577aa54f76789deb99aebf824d49b8f1e3`；baseline source fingerprint `3584b306f08473473ca2d86fe49fe9577aa54f76789deb99aebf824d49b8f1e3`；benchmark fingerprint `2207568945fc8068350c320309cfd909853f7180aedc1c3d9e5ac9335b8a240d`；measurement fingerprint `853fe7fa9a72175fd01839a43b71f2b47334fd796c8f6c55d49349b8befb81d6`。基线提交：`b396df9af0c0bf1266e7926c9901beeea604e303`。原始日志、预检 profile、冻结 workload plan 和 JSON 摘要保存在 `/tmp/allocx-tree-20261215T081345Z`。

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
| standard | `btree-api/map/clear/33911` | 30 | 230462.000 | 955.500 | 47783.000 | 480.000 | 0.206714 | 0.205782–0.208679 | not-applicable | 0.208157 | 0.991844 (0.984306–1.003150) |
| standard | `btree-api/map/clone/33911` | 30 | 55133.000 | 510.000 | 55903.000 | 200.000 | 1.017868 | 1.010886–1.023141 | not-applicable | 1.015807 | 0.997942 (0.995365–1.004401) |
| standard | `btree-api/map/get-mut/33911` | 30 | 678176.000 | 3945.500 | 474645.500 | 1954.500 | 0.701020 | 0.697352–0.703417 | not-applicable | 0.699484 | 1.001627 (0.999925–1.002855) |
| standard | `btree-api/map/iterate-interleaved-ends/33911` | 30 | 37112.000 | 115.000 | 34502.000 | 154.500 | 0.931011 | 0.928605–0.933265 | not-applicable | 0.923391 | 1.013489 (1.007702–1.014881) |
| standard | `btree-api/map/iterate-nth-back/33911` | 30 | 17946.000 | 31.667 | 4273.333 | 40.000 | 0.238017 | 0.235620–0.239949 | not-applicable | 0.237967 | 0.997961 (0.992284–1.016159) |
| standard | `btree-api/map/iterate-nth/33911` | 30 | 10296.833 | 62.250 | 5147.333 | 47.416 | 0.498447 | 0.496032–0.503656 | not-applicable | 0.490710 | 1.004083 (0.997563–1.041428) |
| standard | `btree-api/map/iterate/33911` | 30 | 20481.500 | 115.000 | 19011.000 | 215.000 | 0.927739 | 0.921181–0.934613 | not-applicable | 0.930942 | 0.991908 (0.986494–1.003430) |
| standard | `btree-api/map/pop-first/33911` | 30 | 521512.500 | 2780.500 | 358664.000 | 2530.000 | 0.686906 | 0.682264–0.693953 | not-applicable | 0.687298 | 0.998490 (0.982188–1.012062) |
| standard | `btree-api/map/pop-last/33911` | 30 | 534264.000 | 3195.500 | 300576.000 | 1599.500 | 0.563092 | 0.559704–0.566904 | not-applicable | 0.562469 | 1.002490 (0.989211–1.010461) |
| standard | `btree-api/map/range-hit/33911` | 30 | 12936.000 | 55.000 | 13691.000 | 115.000 | 1.059679 | 1.053366–1.065823 | not-applicable | 1.055296 | 1.008434 (1.000294–1.011843) |
| standard | `btree-api/map/range-miss/33911` | 30 | 45.260 | 1.565 | 65.462 | 6.111 | 1.645890 | 1.469766–1.670175 | not-applicable | 1.684949 | 1.062555 (1.021516–1.076822) |
| standard | `btree-api/map/range-nth-back/33911` | 30 | 6909.000 | 23.750 | 2508.875 | 26.250 | 0.362102 | 0.359415–0.366224 | not-applicable | 0.368962 | 0.984782 (0.970171–0.993998) |
| standard | `btree-api/map/range-nth/33911` | 30 | 9631.750 | 19.875 | 2835.125 | 26.125 | 0.294542 | 0.292044–0.295847 | not-applicable | 0.291675 | 1.004052 (0.999073–1.012882) |
| standard | `btree-api/set/iterate-interleaved-ends/33911` | 30 | 33992.000 | 135.000 | 28301.500 | 175.000 | 0.831438 | 0.827743–0.836313 | not-applicable | 0.838545 | 0.994318 (0.938910–1.005120) |
| standard | `btree-api/set/iterate-nth-back/33911` | 30 | 17889.166 | 56.834 | 3943.667 | 35.000 | 0.220267 | 0.218974–0.222231 | not-applicable | 0.216739 | 1.015479 (1.007739–1.028881) |
| standard | `btree-api/set/iterate-nth/33911` | 30 | 15204.334 | 133.167 | 4610.500 | 26.834 | 0.304165 | 0.301302–0.305436 | not-applicable | 0.297010 | 1.008791 (0.994276–1.048624) |
| standard | `btree-api/set/iterate/33911` | 30 | 24931.500 | 125.000 | 17071.000 | 100.000 | 0.684431 | 0.681390–0.688051 | not-applicable | 0.687940 | 0.999708 (0.989854–1.008618) |
| standard | `btree-api/set/pop-first/33911` | 30 | 390831.000 | 3300.000 | 248033.000 | 2155.500 | 0.633623 | 0.631739–0.640794 | not-applicable | 0.627950 | 1.009137 (0.995198–1.022117) |
| standard | `btree-api/set/pop-last/33911` | 30 | 396641.000 | 2380.500 | 229392.000 | 2635.000 | 0.577966 | 0.569460–0.581611 | not-applicable | 0.576131 | 0.995643 (0.991139–1.007433) |
| standard | `btree-api/set/range-hit/33911` | 30 | 9834.750 | 58.417 | 4430.166 | 85.084 | 0.452135 | 0.445032–0.456460 | not-applicable | 0.476438 | 0.961661 (0.937780–0.975922) |
| standard | `btree-api/set/range-miss/33911` | 30 | 29.941 | 1.006 | 56.883 | 3.955 | 1.823654 | 1.780900–1.984330 | not-applicable | 2.094152 | 0.947829 (0.914683–0.980506) |
| standard | `btree-api/set/range-nth-back/33911` | 30 | 9161.450 | 32.350 | 2269.100 | 7.875 | 0.247514 | 0.246128–0.249017 | not-applicable | 0.249186 | 0.988040 (0.984820–0.996588) |
| standard | `btree-api/set/range-nth/33911` | 30 | 7831.750 | 40.000 | 2445.250 | 16.125 | 0.312363 | 0.309474–0.316131 | not-applicable | 0.314514 | 1.009304 (0.991797–1.013559) |
| standard | `btree-set/working-set/insert/ascending/33911` | 30 | 949901.000 | 8835.500 | 849950.500 | 4755.000 | 0.895658 | 0.886683–0.904784 | not-applicable | 0.893953 | 0.999570 (0.995382–1.006317) |
| standard | `btree-set/working-set/insert/random/33911` | 30 | 1656369.500 | 10901.500 | 2264465.000 | 6463.000 | 1.370198 | 1.362805–1.378785 | not-applicable | 1.369330 | 1.000408 (0.997526–1.001902) |
| standard | `btree-set/working-set/insert/reverse/33911` | 30 | 591447.000 | 7880.000 | 437233.500 | 4520.000 | 0.733081 | 0.730377–0.740216 | not-applicable | 0.742793 | 0.999006 (0.986022–1.004373) |
| standard | `btree-set/working-set/lookup-hit/random/items-33911/queries-4096` | 30 | 159263.000 | 1885.000 | 109351.000 | 1010.000 | 0.678564 | 0.671181–0.687425 | not-applicable | 0.680478 | 0.983330 (0.977304–0.989030) |
| standard | `btree-set/working-set/lookup-hit/sequential/items-33911/queries-4096` | 30 | 116232.000 | 1269.000 | 72739.000 | 2755.000 | 0.613341 | 0.603424–0.624781 | not-applicable | 0.623195 | 0.990630 (0.986381–0.996521) |
| standard | `btree-set/working-set/lookup-hit/skewed-hot/items-33911/queries-4096` | 30 | 91394.500 | 3925.000 | 89304.500 | 450.000 | 0.975329 | 0.938708–1.003425 | not-applicable | 0.958846 | 1.001461 (0.997008–1.004775) |
| standard | `btree-set/working-set/lookup-miss/sequential/items-33911/queries-4096` | 30 | 115781.000 | 1269.500 | 63888.500 | 294.500 | 0.550761 | 0.547049–0.556531 | not-applicable | 0.550677 | 1.002295 (1.000549–1.007301) |
| standard | `btree-set/working-set/remove-random/33911` | 30 | 1620112.000 | 10796.000 | 2335306.500 | 12636.500 | 1.441431 | 1.436099–1.450100 | not-applicable | 1.443789 | 1.003870 (0.997715–1.008006) |
| standard | `btree-set/working-set/remove-sequential/33911` | 30 | 425662.500 | 5650.500 | 545004.500 | 7685.000 | 1.287176 | 1.268160–1.297629 | not-applicable | 1.276172 | 1.006889 (0.995962–1.022167) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/insert-ascending/33911` | 30 | 6493615.500 | 12866.500 | 3060559.000 | 6644.500 | 0.471437 | 0.470655–0.472231 | not-applicable | 0.471805 | 0.997074 (0.995743–0.998593) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/insert-random/33911` | 30 | 4871391.000 | 14621.000 | 3967806.000 | 9722.500 | 0.816054 | 0.812840–0.817093 | not-applicable | 0.815303 | 0.999293 (0.996828–1.001296) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/random/insert-ascending/items-33911/queries-4096` | 30 | 557320.500 | 3819.500 | 335423.500 | 6514.500 | 0.589485 | 0.583654–0.608926 | not-applicable | 0.588216 | 0.997150 (0.995812–1.002001) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/random/insert-random/items-33911/queries-4096` | 30 | 562850.000 | 5006.000 | 361699.000 | 8291.000 | 0.639536 | 0.624054–0.649477 | not-applicable | 0.638316 | 1.005173 (1.000494–1.008390) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/sequential/insert-ascending/items-33911/queries-4096` | 30 | 519047.500 | 4880.500 | 309691.500 | 6455.500 | 0.593419 | 0.579604–0.601707 | not-applicable | 0.588117 | 0.998337 (0.995865–1.001505) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/sequential/insert-random/items-33911/queries-4096` | 30 | 527543.000 | 4770.000 | 343183.000 | 10395.500 | 0.651692 | 0.630477–0.659257 | not-applicable | 0.651596 | 1.000975 (0.991455–1.002564) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/skewed-hot/insert-ascending/items-33911/queries-4096` | 30 | 333642.500 | 1715.000 | 293566.000 | 375.000 | 0.882102 | 0.878287–0.883874 | not-applicable | 0.873500 | 1.001851 (1.000410–1.003812) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/skewed-hot/insert-random/items-33911/queries-4096` | 30 | 336583.000 | 1730.000 | 339489.000 | 689.000 | 1.008573 | 1.002594–1.010919 | not-applicable | 1.001980 | 1.000118 (0.995405–1.000930) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-miss/ascending/items-33911/queries-4096` | 30 | 537909.000 | 2615.000 | 334728.000 | 6865.000 | 0.610602 | 0.597772–0.624533 | not-applicable | 0.610244 | 1.000425 (0.994626–1.003419) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-miss/random/items-33911/queries-4096` | 30 | 542779.000 | 4730.000 | 361069.500 | 7885.500 | 0.659336 | 0.647319–0.673518 | not-applicable | 0.661345 | 1.003411 (0.999327–1.007837) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/remove-random/insert-ascending/33911` | 30 | 4868589.000 | 7866.000 | 4061326.000 | 6586.500 | 0.834110 | 0.832580–0.835735 | not-applicable | 0.833123 | 1.000415 (0.997929–1.002352) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/remove-random/insert-random/33911` | 30 | 4874973.500 | 9842.000 | 3954795.500 | 9392.500 | 0.810258 | 0.809029–0.813222 | not-applicable | 0.808834 | 1.003157 (1.000529–1.005496) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/remove-sequential/insert-ascending/33911` | 30 | 1578674.500 | 32717.000 | 3634119.000 | 19439.500 | 2.320422 | 2.284785–2.343926 | not-applicable | 2.329092 | 0.998760 (0.992239–1.006303) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/remove-sequential/insert-random/33911` | 30 | 4876184.000 | 10429.000 | 3923655.500 | 7745.000 | 0.804556 | 0.803199–0.806156 | not-applicable | 0.802602 | 1.004931 (1.000815–1.006080) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/insert/random` | 30 | 22066.000 | 1060.000 | 25661.000 | 995.000 | 1.177995 | 1.166468–1.186631 | not-applicable | 1.185012 | 0.981323 (0.949786–1.003306) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/random/contains-key` | 30 | 168499.000 | 3510.500 | 157933.500 | 6090.500 | 0.901455 | 0.889691–0.937659 | not-applicable | 0.902076 | 0.999032 (0.996132–1.001169) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/random/get` | 30 | 159124.000 | 1405.500 | 155148.000 | 4560.000 | 0.943421 | 0.933105–0.987878 | not-applicable | 0.933805 | 1.000837 (0.999113–1.003401) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/random/get-value` | 30 | 164418.000 | 2875.500 | 172424.000 | 3560.000 | 1.040638 | 1.019321–1.060328 | not-applicable | 1.019924 | 1.010817 (0.998590–1.024554) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/sequential/contains-key` | 30 | 109195.500 | 1274.500 | 102891.000 | 1974.500 | 0.937492 | 0.927033–0.945829 | not-applicable | 0.927052 | 1.000979 (0.996436–1.010695) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/sequential/get` | 30 | 101721.000 | 1704.500 | 101880.500 | 3035.500 | 0.985966 | 0.978412–1.006774 | not-applicable | 0.969225 | 1.000910 (0.997855–1.005111) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/sequential/get-value` | 30 | 102690.500 | 1140.000 | 110436.000 | 2065.500 | 1.073899 | 1.056537–1.083456 | not-applicable | 1.060101 | 1.000927 (0.997952–1.008513) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/skewed-hot/contains-key` | 30 | 83515.000 | 1070.000 | 110371.000 | 1580.500 | 1.295996 | 1.267926–1.324642 | not-applicable | 1.316070 | 0.994974 (0.990681–0.998791) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/skewed-hot/get` | 30 | 84284.500 | 995.500 | 110360.500 | 1789.500 | 1.310678 | 1.288077–1.324059 | not-applicable | 1.329113 | 0.997356 (0.990191–1.008205) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/skewed-hot/get-value` | 30 | 84864.000 | 2685.500 | 120612.000 | 2536.000 | 1.433860 | 1.405240–1.476107 | not-applicable | 1.407606 | 1.006827 (0.994778–1.019350) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-miss/random/contains-key` | 30 | 182055.000 | 1845.000 | 111286.000 | 2705.500 | 0.592317 | 0.588333–0.623200 | not-applicable | 0.602329 | 0.996661 (0.992320–0.998865) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-miss/random/get` | 30 | 177350.000 | 2715.000 | 113056.000 | 3480.000 | 0.616778 | 0.610028–0.646544 | not-applicable | 0.615085 | 0.999340 (0.996969–1.001928) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/remove/random` | 30 | 28876.500 | 1935.500 | 33972.000 | 7525.500 | 1.259820 | 0.906369–1.315199 | not-applicable | 1.094669 | 1.011264 (1.003194–1.030868) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/update/random` | 30 | 55513.000 | 2670.000 | 73684.000 | 5030.500 | 1.309259 | 1.221338–1.456160 | not-applicable | 1.312838 | 1.001262 (0.996719–1.005832) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/insert/random` | 30 | 21666.000 | 1055.500 | 24091.500 | 780.000 | 1.119440 | 1.108671–1.137520 | not-applicable | 1.131109 | 0.991304 (0.983997–1.006438) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/random/contains-key` | 30 | 148808.500 | 3700.500 | 156073.000 | 4310.000 | 1.005920 | 0.986154–1.042593 | not-applicable | 0.993927 | 1.002271 (0.996339–1.013064) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/random/get` | 30 | 162244.000 | 3080.000 | 155478.000 | 4191.000 | 0.919161 | 0.910182–0.973319 | not-applicable | 0.912115 | 1.005459 (1.001187–1.009380) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/random/get-value` | 30 | 147982.500 | 3005.000 | 157558.000 | 3100.500 | 1.037800 | 1.015895–1.071197 | not-applicable | 1.027572 | 1.002690 (0.998161–1.008862) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/sequential/contains-key` | 30 | 96515.000 | 2455.000 | 98875.000 | 2294.500 | 1.019869 | 0.988638–1.039458 | not-applicable | 1.015573 | 0.995819 (0.989549–1.003166) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/sequential/get` | 30 | 107256.000 | 2000.000 | 96730.000 | 1805.000 | 0.905740 | 0.883067–0.909694 | not-applicable | 0.911570 | 0.995196 (0.994477–0.999585) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/sequential/get-value` | 30 | 95485.500 | 2775.500 | 93510.000 | 1975.000 | 0.967476 | 0.944779–0.987025 | not-applicable | 0.971155 | 0.998145 (0.994086–1.001817) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/skewed-hot/contains-key` | 30 | 78114.000 | 2805.000 | 110410.500 | 755.500 | 1.428626 | 1.404198–1.462567 | not-applicable | 1.440617 | 1.008550 (0.999358–1.013539) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/skewed-hot/get` | 30 | 82624.500 | 1325.000 | 109836.000 | 1221.000 | 1.320376 | 1.286746–1.343994 | not-applicable | 1.312110 | 1.005001 (1.003240–1.010995) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/skewed-hot/get-value` | 30 | 77964.500 | 2200.500 | 111761.000 | 1480.000 | 1.439692 | 1.412239–1.461485 | not-applicable | 1.422397 | 1.001981 (0.995113–1.008837) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-miss/random/contains-key` | 30 | 164948.500 | 2270.000 | 111230.500 | 3190.000 | 0.657106 | 0.647981–0.682413 | not-applicable | 0.642666 | 1.005458 (1.000139–1.008995) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-miss/random/get` | 30 | 176724.500 | 1459.500 | 111481.000 | 2530.000 | 0.610767 | 0.607002–0.637532 | not-applicable | 0.609448 | 1.004461 (1.000664–1.006778) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/remove/random` | 30 | 28256.500 | 1999.500 | 37422.000 | 4815.000 | 1.441744 | 1.159183–1.503149 | not-applicable | 1.363840 | 1.006178 (0.991236–1.022514) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/update/random` | 30 | 52428.000 | 2770.000 | 69933.500 | 5060.500 | 1.267361 | 1.225206–1.456483 | not-applicable | 1.413960 | 0.993282 (0.986600–1.008365) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/insert/random` | 30 | 21131.500 | 1530.500 | 24356.000 | 890.000 | 1.181940 | 1.160307–1.200087 | not-applicable | 1.184750 | 0.998015 (0.993823–1.004724) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/random/contains-key` | 30 | 141992.500 | 2945.500 | 112861.000 | 3850.000 | 0.769745 | 0.753356–0.807410 | not-applicable | 0.769196 | 1.001639 (0.994619–1.006359) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/random/get` | 30 | 145662.500 | 4280.000 | 111450.500 | 3924.500 | 0.744915 | 0.727319–0.778593 | not-applicable | 0.746878 | 1.006378 (0.998637–1.009673) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/random/get-value` | 30 | 153953.000 | 5625.500 | 129812.000 | 3605.000 | 0.775417 | 0.760119–0.873633 | not-applicable | 0.788764 | 1.000063 (0.995179–1.005684) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/sequential/contains-key` | 30 | 104465.000 | 4185.000 | 74399.000 | 4500.000 | 0.686835 | 0.672374–0.717779 | not-applicable | 0.682856 | 1.008958 (1.003382–1.013512) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/sequential/get` | 30 | 107560.500 | 2595.000 | 74634.000 | 4890.500 | 0.657503 | 0.632936–0.701788 | not-applicable | 0.668106 | 1.010374 (0.999860–1.012928) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/sequential/get-value` | 30 | 108005.500 | 3265.000 | 87859.500 | 1350.000 | 0.808007 | 0.791692–0.831595 | not-applicable | 0.827639 | 0.994381 (0.980761–0.997634) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/skewed-hot/contains-key` | 30 | 69054.000 | 3190.500 | 90819.500 | 444.500 | 1.318273 | 1.248899–1.347496 | not-applicable | 1.325899 | 1.008410 (1.004341–1.010237) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/skewed-hot/get` | 30 | 71978.500 | 3660.500 | 89230.000 | 295.500 | 1.253381 | 1.207355–1.273959 | not-applicable | 1.296931 | 1.001178 (0.998767–1.006327) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/skewed-hot/get-value` | 30 | 72063.500 | 3220.000 | 97100.000 | 270.000 | 1.341680 | 1.313606–1.379078 | not-applicable | 1.348885 | 0.999267 (0.994870–1.001495) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-miss/random/contains-key` | 30 | 144203.000 | 3745.000 | 74469.000 | 1040.000 | 0.511847 | 0.501431–0.527410 | not-applicable | 0.514059 | 0.990003 (0.983738–0.998645) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-miss/random/get` | 30 | 151718.000 | 3235.000 | 74599.000 | 800.000 | 0.492488 | 0.484442–0.506308 | not-applicable | 0.495553 | 0.999460 (0.983036–1.002092) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/remove/random` | 30 | 27836.500 | 1829.500 | 33046.500 | 2365.000 | 1.207030 | 1.135492–1.248591 | not-applicable | 1.219761 | 1.004218 (0.996790–1.011495) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/update/random` | 30 | 50207.500 | 5610.500 | 63588.500 | 3130.500 | 1.220795 | 1.184412–1.494987 | not-applicable | 1.192929 | 1.011239 (1.005501–1.015738) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/insert/random` | 30 | 19701.000 | 1290.000 | 23321.000 | 1080.000 | 1.214018 | 1.191601–1.238405 | not-applicable | 1.202380 | 1.006837 (1.004208–1.012262) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/random/contains-key` | 30 | 137328.000 | 3630.000 | 107656.000 | 2945.000 | 0.774120 | 0.757013–0.795548 | not-applicable | 0.763001 | 1.007968 (1.004337–1.011549) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/random/get` | 30 | 137718.000 | 2691.000 | 108775.500 | 2755.500 | 0.763768 | 0.749468–0.792774 | not-applicable | 0.755668 | 1.002648 (0.999677–1.005836) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/random/get-value` | 30 | 141728.000 | 3465.500 | 109986.000 | 2730.000 | 0.765760 | 0.752963–0.794017 | not-applicable | 0.755792 | 1.002423 (0.999432–1.005115) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/sequential/contains-key` | 30 | 96725.500 | 3045.500 | 69834.000 | 2125.500 | 0.723536 | 0.691292–0.728889 | not-applicable | 0.695868 | 1.007762 (1.004810–1.014163) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/sequential/get` | 30 | 97450.500 | 2785.000 | 69528.000 | 2374.000 | 0.700434 | 0.679758–0.713522 | not-applicable | 0.696930 | 1.002786 (1.001672–1.008704) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/sequential/get-value` | 30 | 99540.000 | 2730.000 | 71184.000 | 2490.500 | 0.705468 | 0.689863–0.717539 | not-applicable | 0.690135 | 1.011383 (1.005506–1.015632) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/skewed-hot/contains-key` | 30 | 66484.000 | 2535.500 | 89610.000 | 640.000 | 1.316093 | 1.240975–1.368581 | not-applicable | 1.308190 | 1.003194 (0.998378–1.007319) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/skewed-hot/get` | 30 | 67663.500 | 1869.500 | 90135.000 | 560.000 | 1.334015 | 1.302110–1.348278 | not-applicable | 1.301632 | 1.010333 (1.004147–1.013993) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/skewed-hot/get-value` | 30 | 69159.000 | 1934.500 | 91650.000 | 425.500 | 1.318770 | 1.277645–1.334811 | not-applicable | 1.318145 | 1.003947 (0.998894–1.007528) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-miss/random/contains-key` | 30 | 138592.500 | 1845.500 | 72009.000 | 555.000 | 0.519667 | 0.514630–0.523965 | not-applicable | 0.513174 | 1.003542 (1.001388–1.005220) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-miss/random/get` | 30 | 140618.000 | 2851.000 | 72159.000 | 645.000 | 0.513435 | 0.507122–0.520334 | not-applicable | 0.508273 | 1.005222 (1.000554–1.008015) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/remove/random` | 30 | 24591.000 | 1420.500 | 30771.500 | 2059.500 | 1.286789 | 1.235011–1.304428 | not-applicable | 1.263291 | 1.002696 (0.994880–1.010774) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/update/random` | 30 | 47902.500 | 990.500 | 61469.000 | 1590.500 | 1.261389 | 1.248840–1.309829 | not-applicable | 1.278436 | 0.999330 (0.998262–1.001121) |
| layout | `btree/layout/set/key-32-bytes/working-set/33911/insert/random` | 30 | 17501.000 | 680.000 | 22521.500 | 995.000 | 1.267356 | 1.246341–1.293908 | not-applicable | 1.267873 | 0.998671 (0.993739–1.013434) |
| layout | `btree/layout/set/key-32-bytes/working-set/33911/lookup-hit/random` | 30 | 154603.000 | 3110.000 | 153173.000 | 4226.000 | 0.967634 | 0.959371–1.021740 | not-applicable | 0.963010 | 0.999952 (0.993033–1.015431) |
| layout | `btree/layout/set/key-32-bytes/working-set/33911/lookup-hit/sequential` | 30 | 99930.500 | 2375.500 | 97455.000 | 2335.000 | 0.955669 | 0.944442–0.997654 | not-applicable | 0.966766 | 1.000792 (0.995528–1.005696) |
| layout | `btree/layout/set/key-32-bytes/working-set/33911/lookup-hit/skewed-hot` | 30 | 81064.000 | 1515.000 | 110071.000 | 770.000 | 1.345475 | 1.287979–1.371990 | not-applicable | 1.307502 | 0.999726 (0.995455–1.003792) |
| layout | `btree/layout/set/key-32-bytes/working-set/33911/lookup-miss/random` | 30 | 177249.500 | 2585.500 | 111816.000 | 2565.000 | 0.611015 | 0.602032–0.645318 | not-applicable | 0.613866 | 1.005189 (0.996099–1.018802) |
| layout | `btree/layout/set/key-32-bytes/working-set/33911/remove/random` | 30 | 25616.500 | 2090.500 | 30301.500 | 3475.500 | 1.258015 | 1.050371–1.397681 | not-applicable | 1.324619 | 0.957415 (0.919227–1.010737) |
| layout | `btree/layout/set/key-32-bytes/working-set/33911/update/random` | 30 | 46732.000 | 4279.500 | 62629.000 | 4139.500 | 1.284363 | 1.205780–1.528128 | not-applicable | 1.414507 | 0.997525 (0.987974–1.002836) |
| layout | `btree/layout/set/key-4-bytes/working-set/33911/insert/random` | 30 | 18611.000 | 1595.000 | 22077.000 | 1031.000 | 1.212354 | 1.178566–1.233547 | not-applicable | 1.206590 | 0.990969 (0.985214–0.993755) |
| layout | `btree/layout/set/key-4-bytes/working-set/33911/lookup-hit/random` | 30 | 155708.500 | 2260.500 | 104491.000 | 2445.000 | 0.665410 | 0.660571–0.681996 | not-applicable | 0.670609 | 0.991215 (0.987987–0.993336) |
| layout | `btree/layout/set/key-4-bytes/working-set/33911/lookup-hit/sequential` | 30 | 111776.000 | 825.000 | 69079.000 | 1940.000 | 0.616752 | 0.607873–0.624501 | not-applicable | 0.617436 | 0.997003 (0.993068–1.003618) |
| layout | `btree/layout/set/key-4-bytes/working-set/33911/lookup-hit/skewed-hot` | 30 | 87770.000 | 2585.500 | 88934.500 | 514.500 | 1.008310 | 0.981121–1.026779 | not-applicable | 1.004920 | 0.999511 (0.991795–1.003601) |
| layout | `btree/layout/set/key-4-bytes/working-set/33911/lookup-miss/random` | 30 | 158934.000 | 1880.500 | 70879.000 | 280.000 | 0.444862 | 0.436550–0.449142 | not-applicable | 0.446718 | 0.994539 (0.993335–0.995451) |
| layout | `btree/layout/set/key-4-bytes/working-set/33911/remove/random` | 30 | 22411.000 | 1955.000 | 16626.000 | 3865.000 | 0.816342 | 0.647857–0.884445 | not-applicable | 0.812636 | 0.996991 (0.993477–1.000810) |
| layout | `btree/layout/set/key-4-bytes/working-set/33911/update/random` | 30 | 44868.000 | 745.000 | 56753.000 | 890.000 | 1.265545 | 1.256730–1.279788 | not-applicable | 1.270560 | 1.002117 (0.997340–1.004740) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/insert-ascending/33911` | 30 | 1214454.500 | 4660.500 | 1113064.500 | 8574.500 | 0.915930 | 0.908539–0.922072 | not-applicable | 0.920292 | 1.000729 (0.998217–1.009670) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/insert-random/33911` | 30 | 2086407.000 | 6255.500 | 2897041.000 | 8976.000 | 1.386380 | 1.384910–1.391465 | not-applicable | 1.391168 | 0.998500 (0.994830–1.001481) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/random/insert-ascending/items-33911/queries-4096` | 30 | 177354.000 | 2734.500 | 160758.500 | 4180.500 | 0.894550 | 0.883569–0.918686 | not-applicable | 0.935898 | 1.003968 (1.002222–1.005198) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/random/insert-random/items-33911/queries-4096` | 30 | 173619.500 | 1474.500 | 206591.000 | 6740.500 | 1.169310 | 1.135952–1.218459 | not-applicable | 1.169166 | 0.998598 (0.995104–1.003992) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/sequential/insert-ascending/items-33911/queries-4096` | 30 | 102290.500 | 2490.000 | 102100.000 | 2746.000 | 0.990487 | 0.959081–0.994492 | not-applicable | 0.995264 | 1.002276 (0.998794–1.005486) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/sequential/insert-random/items-33911/queries-4096` | 30 | 100375.500 | 764.500 | 161648.000 | 4431.000 | 1.600316 | 1.550051–1.617334 | not-applicable | 1.602959 | 0.999920 (0.994557–1.004576) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/skewed-hot/insert-ascending/items-33911/queries-4096` | 30 | 88324.500 | 3750.000 | 109280.500 | 1510.000 | 1.224305 | 1.203889–1.275535 | not-applicable | 1.271175 | 0.992370 (0.980263–1.000103) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/skewed-hot/insert-random/items-33911/queries-4096` | 30 | 88600.000 | 2955.000 | 146933.000 | 2295.500 | 1.664454 | 1.632452–1.683185 | not-applicable | 1.678798 | 1.005227 (1.002757–1.008263) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-miss/ascending/items-33911/queries-4096` | 30 | 117371.000 | 2875.000 | 90155.000 | 160.000 | 0.769449 | 0.748754–0.779670 | not-applicable | 0.771265 | 1.003401 (1.000445–1.004167) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-miss/random/items-33911/queries-4096` | 30 | 117087.000 | 1745.000 | 143888.000 | 1705.500 | 1.218068 | 1.199147–1.238989 | not-applicable | 1.236945 | 1.000206 (0.999238–1.002278) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/remove-random/insert-ascending/33911` | 30 | 1966749.000 | 11437.000 | 3262081.500 | 34478.500 | 1.658213 | 1.651637–1.668165 | not-applicable | 1.661274 | 1.001756 (0.994512–1.004630) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/remove-random/insert-random/33911` | 30 | 1982956.000 | 14371.500 | 3110899.500 | 16960.500 | 1.576299 | 1.561844–1.582641 | not-applicable | 1.561747 | 1.006484 (1.001239–1.009767) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/remove-sequential/insert-ascending/33911` | 30 | 1215865.500 | 28856.500 | 1127936.000 | 7916.000 | 0.934519 | 0.921755–0.948614 | not-applicable | 1.237703 | 0.998911 (0.990167–1.006505) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/remove-sequential/insert-random/33911` | 30 | 1983270.500 | 7590.000 | 3047694.000 | 25908.500 | 1.539603 | 1.528039–1.552144 | not-applicable | 1.551268 | 0.999118 (0.993281–1.002200) |
| standard | `btree/working-set/insert/ascending/33911` | 30 | 969771.500 | 10221.000 | 913128.500 | 6265.000 | 0.941373 | 0.937554–0.951288 | not-applicable | 0.951000 | 0.997917 (0.990819–1.003695) |
| standard | `btree/working-set/insert/random/33911` | 30 | 1774520.000 | 12541.000 | 2401535.000 | 13654.000 | 1.352922 | 1.348152–1.362353 | not-applicable | 1.360037 | 0.999119 (0.996014–1.002211) |
| standard | `btree/working-set/insert/reverse/33911` | 30 | 600297.000 | 10435.500 | 485411.000 | 5425.500 | 0.814712 | 0.800490–0.825760 | not-applicable | 0.795049 | 1.014478 (0.995722–1.020350) |
| standard | `btree/working-set/lookup-hit/random/items-33911/queries-4096` | 30 | 160868.000 | 2304.500 | 112981.500 | 4505.500 | 0.690174 | 0.663631–0.708789 | not-applicable | 0.690525 | 0.994938 (0.992246–1.003640) |
| standard | `btree/working-set/lookup-hit/sequential/items-33911/queries-4096` | 30 | 114171.000 | 1660.000 | 72734.000 | 1620.000 | 0.638052 | 0.613647–0.641822 | not-applicable | 0.617781 | 0.992525 (0.988642–1.005042) |
| standard | `btree/working-set/lookup-hit/skewed-hot/items-33911/queries-4096` | 30 | 89180.000 | 3325.000 | 90545.000 | 465.500 | 1.014914 | 0.983715–1.039983 | not-applicable | 1.023501 | 0.996694 (0.993266–0.999117) |
| standard | `btree/working-set/lookup-miss/sequential/items-33911/queries-4096` | 30 | 117916.500 | 1400.000 | 62408.000 | 505.500 | 0.528252 | 0.521645–0.534572 | not-applicable | 0.529935 | 0.992283 (0.990376–0.994563) |
| standard | `btree/working-set/remove-random/33911` | 30 | 2010182.500 | 10929.000 | 2536502.000 | 13591.500 | 1.258953 | 1.255884–1.263785 | not-applicable | 1.264009 | 0.999761 (0.997579–1.003115) |
| standard | `btree/working-set/remove-sequential/33911` | 30 | 489746.000 | 7180.500 | 638484.000 | 11221.000 | 1.309002 | 1.304213–1.322241 | not-applicable | 1.308456 | 0.983745 (0.961680–1.008187) |

复现：`python3 scripts/bench-tree.py --tree btree --baseline-commit b396df9af0c0bf1266e7926c9901beeea604e303 --working-set small --part all --seed 0x4a6f792120261209`。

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
