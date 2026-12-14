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

Candidate source fingerprint `94145d8fcef8e989425937f3c5183ed2d3831993fa92db9aa662770a9cab721e`；baseline source fingerprint `94145d8fcef8e989425937f3c5183ed2d3831993fa92db9aa662770a9cab721e`；benchmark fingerprint `90c9830eb6637eb68c09c61a5577511f55befc12835b5c00207c6307b14abe70`；measurement fingerprint `fb5253f82f83cb49cc11e24bec13bc9e16c9aaaa18a9f13f05794cab26dfee33`。基线提交：`79702c781dd89964849a9eaa4a8e13c77944be3e`。原始日志、预检 profile、冻结 workload plan 和 JSON 摘要保存在 `/tmp/allocx-tree-20261214T104934Z`。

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
| standard | `btree-api/map/clear/33911` | 30 | 229003.000 | 660.000 | 45890.000 | 1600.000 | 0.200199 | 0.196773–0.240921 | not-applicable | 0.194238 | 1.029903 (1.009089–1.236459) |
| standard | `btree-api/map/clone/33911` | 30 | 55145.500 | 354.500 | 56500.500 | 325.000 | 1.022896 | 1.016299–1.030970 | not-applicable | 1.029993 | 1.000355 (0.995637–1.008041) |
| standard | `btree-api/map/get-mut/33911` | 30 | 689672.500 | 3810.000 | 955351.500 | 3960.000 | 1.388334 | 1.378720–1.393714 | not-applicable | 1.384873 | 1.004254 (1.001906–1.005987) |
| standard | `btree-api/map/iterate-interleaved-ends/33911` | 30 | 36815.000 | 204.000 | 32920.000 | 480.000 | 0.887774 | 0.885943–0.889511 | not-applicable | 0.886831 | 1.009496 (1.001983–1.132888) |
| standard | `btree-api/map/iterate-nth-back/33911` | 30 | 14532.167 | 96.667 | 4268.334 | 115.000 | 0.289607 | 0.287870–0.291843 | not-applicable | 0.290739 | 1.009946 (0.998417–1.039456) |
| standard | `btree-api/map/iterate-nth/33911` | 30 | 15071.666 | 174.999 | 4728.334 | 150.001 | 0.309013 | 0.306581–0.312981 | not-applicable | 0.306279 | 1.048188 (1.025951–1.154854) |
| standard | `btree-api/map/iterate/33911` | 30 | 24475.500 | 150.000 | 30710.000 | 229.500 | 1.250480 | 1.244222–1.254506 | not-applicable | 1.245027 | 1.011148 (1.005581–1.131935) |
| standard | `btree-api/map/pop-first/33911` | 30 | 500151.000 | 3205.000 | 358099.500 | 3760.000 | 0.715719 | 0.710441–0.725169 | not-applicable | 0.697613 | 1.006237 (0.991793–1.016738) |
| standard | `btree-api/map/pop-last/33911` | 30 | 516430.500 | 2835.500 | 296963.500 | 1529.500 | 0.575236 | 0.571488–0.579036 | not-applicable | 0.576742 | 0.999262 (0.991903–1.006324) |
| standard | `btree-api/map/range-hit/33911` | 30 | 12750.000 | 34.500 | 13610.500 | 80.500 | 1.065788 | 1.058834–1.068966 | not-applicable | 1.055335 | 1.008517 (1.003315–1.013125) |
| standard | `btree-api/map/range-miss/33911` | 30 | 42.046 | 1.461 | 108.572 | 9.739 | 2.497894 | 2.374440–3.002577 | not-applicable | 2.643007 | 1.176344 (1.029645–1.232936) |
| standard | `btree-api/map/range-nth-back/33911` | 30 | 8998.875 | 85.000 | 2551.250 | 91.250 | 0.279914 | 0.277278–0.281697 | not-applicable | 0.282923 | 1.008446 (0.979393–1.137159) |
| standard | `btree-api/map/range-nth/33911` | 30 | 8052.500 | 47.500 | 2600.000 | 81.250 | 0.320932 | 0.315249–0.325510 | not-applicable | 0.309583 | 1.047920 (1.021582–1.077485) |
| standard | `btree-api/set/iterate-interleaved-ends/33911` | 30 | 25215.000 | 204.500 | 27120.500 | 150.500 | 1.077347 | 1.074797–1.078733 | not-applicable | 1.078064 | 1.009565 (0.993202–1.097074) |
| standard | `btree-api/set/iterate-nth-back/33911` | 30 | 12231.834 | 75.167 | 3865.000 | 56.667 | 0.314080 | 0.312934–0.315134 | not-applicable | 0.309503 | 1.027513 (1.015270–1.142878) |
| standard | `btree-api/set/iterate-nth/33911` | 30 | 10021.666 | 68.166 | 4018.333 | 148.167 | 0.396205 | 0.387204–0.400435 | not-applicable | 0.401200 | 1.027219 (0.950126–1.042863) |
| standard | `btree-api/set/iterate/33911` | 30 | 30225.500 | 160.000 | 28755.500 | 500.000 | 0.944788 | 0.942844–0.950739 | not-applicable | 0.948850 | 1.005425 (0.995668–1.136676) |
| standard | `btree-api/set/pop-first/33911` | 30 | 396814.500 | 8270.000 | 251847.500 | 10845.000 | 0.623165 | 0.616008–0.636155 | not-applicable | 0.624469 | 1.035645 (1.018326–1.113261) |
| standard | `btree-api/set/pop-last/33911` | 30 | 398945.000 | 6280.500 | 229242.500 | 4295.000 | 0.570847 | 0.569392–0.574569 | not-applicable | 0.602700 | 0.974692 (0.964100–1.065771) |
| standard | `btree-api/set/range-hit/33911` | 30 | 10095.000 | 94.500 | 12300.000 | 195.000 | 1.213773 | 1.209554–1.217630 | not-applicable | 1.215921 | 1.003684 (0.996449–1.125546) |
| standard | `btree-api/set/range-miss/33911` | 30 | 33.182 | 3.237 | 104.340 | 2.424 | 2.771146 | 2.649009–3.112271 | not-applicable | 2.891470 | 1.167046 (0.935437–1.198359) |
| standard | `btree-api/set/range-nth-back/33911` | 30 | 7017.875 | 51.625 | 2315.000 | 53.750 | 0.322759 | 0.318356–0.325034 | not-applicable | 0.318721 | 1.029524 (1.018923–1.051018) |
| standard | `btree-api/set/range-nth/33911` | 30 | 9540.125 | 66.250 | 2303.750 | 60.000 | 0.238300 | 0.236020–0.240223 | not-applicable | 0.247097 | 1.003284 (0.969066–1.106977) |
| standard | `btree-set/working-set/insert/ascending/33911` | 30 | 943686.000 | 8441.000 | 816055.000 | 8325.500 | 0.866434 | 0.859613–0.878243 | not-applicable | 0.866505 | 1.001056 (0.993986–1.033431) |
| standard | `btree-set/working-set/insert/random/33911` | 30 | 1645799.500 | 14369.500 | 2206195.000 | 10970.500 | 1.345807 | 1.329087–1.354672 | not-applicable | 1.344632 | 1.001229 (0.999205–1.003804) |
| standard | `btree-set/working-set/insert/reverse/33911` | 30 | 582207.000 | 11185.000 | 603546.500 | 8214.500 | 1.050723 | 1.030907–1.067062 | not-applicable | 1.048695 | 1.001700 (0.983783–1.011207) |
| standard | `btree-set/working-set/lookup-hit/random/items-33911/queries-4096` | 30 | 164462.000 | 465.000 | 248808.000 | 1924.500 | 1.512483 | 1.507183–1.516825 | not-applicable | 1.558213 | 0.973153 (0.969522–0.979399) |
| standard | `btree-set/working-set/lookup-hit/sequential/items-33911/queries-4096` | 30 | 117757.000 | 1356.000 | 162072.000 | 1055.000 | 1.380761 | 1.375366–1.388811 | not-applicable | 1.361963 | 1.007911 (0.998820–1.016353) |
| standard | `btree-set/working-set/lookup-hit/skewed-hot/items-33911/queries-4096` | 30 | 98286.000 | 2135.000 | 134896.500 | 2310.500 | 1.411615 | 1.363602–1.433792 | not-applicable | 1.412585 | 0.996838 (0.993090–0.999941) |
| standard | `btree-set/working-set/lookup-miss/sequential/items-33911/queries-4096` | 30 | 120456.500 | 2820.000 | 179137.000 | 4865.000 | 1.479914 | 1.423275–1.556325 | not-applicable | 1.476756 | 1.005141 (0.998277–1.010434) |
| standard | `btree-set/working-set/remove-random/33911` | 30 | 1589623.500 | 3825.000 | 2349132.500 | 8436.000 | 1.474582 | 1.469458–1.480943 | not-applicable | 1.472047 | 1.003445 (1.001477–1.005704) |
| standard | `btree-set/working-set/remove-sequential/33911` | 30 | 389950.000 | 3514.500 | 533921.000 | 5359.500 | 1.369038 | 1.349023–1.385864 | not-applicable | 1.367630 | 0.998666 (0.984622–1.002755) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/insert-ascending/33911` | 30 | 6522829.000 | 17574.000 | 3054661.500 | 2792.000 | 0.467935 | 0.467548–0.469189 | not-applicable | 0.469853 | 0.999592 (0.996882–1.000362) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/insert-random/33911` | 30 | 4891617.500 | 9930.000 | 3932756.000 | 7376.000 | 0.803717 | 0.802315–0.805519 | not-applicable | 0.803614 | 1.001123 (1.000274–1.002138) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/random/insert-ascending/items-33911/queries-4096` | 30 | 571767.000 | 2615.000 | 428745.000 | 7950.000 | 0.743314 | 0.730271–0.760329 | not-applicable | 0.751969 | 1.000008 (0.995561–1.002713) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/random/insert-random/items-33911/queries-4096` | 30 | 570317.000 | 4916.000 | 431875.000 | 7755.000 | 0.755758 | 0.742029–0.770415 | not-applicable | 0.756624 | 0.997502 (0.996626–0.999398) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/sequential/insert-ascending/items-33911/queries-4096` | 30 | 531331.000 | 4195.000 | 390979.500 | 5060.000 | 0.738600 | 0.713882–0.745229 | not-applicable | 0.721161 | 0.999782 (0.996651–1.003205) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/sequential/insert-random/items-33911/queries-4096` | 30 | 531496.500 | 3930.000 | 396459.500 | 6179.500 | 0.743836 | 0.723070–0.755931 | not-applicable | 0.747057 | 0.999023 (0.996446–1.000384) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/skewed-hot/insert-ascending/items-33911/queries-4096` | 30 | 345569.000 | 4955.000 | 358804.000 | 1729.500 | 1.039492 | 1.035513–1.053402 | not-applicable | 1.048445 | 1.000520 (0.999873–1.000893) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/skewed-hot/insert-random/items-33911/queries-4096` | 30 | 345359.000 | 3945.500 | 380515.000 | 1806.000 | 1.105736 | 1.098399–1.117716 | not-applicable | 1.100197 | 1.000947 (0.999765–1.001821) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-miss/ascending/items-33911/queries-4096` | 30 | 554116.500 | 3310.500 | 424210.000 | 5360.000 | 0.762398 | 0.735786–0.770871 | not-applicable | 0.749591 | 0.998828 (0.991368–1.000568) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-miss/random/items-33911/queries-4096` | 30 | 555531.500 | 4790.000 | 430160.000 | 5400.000 | 0.771447 | 0.745156–0.781035 | not-applicable | 0.773176 | 0.997525 (0.993509–0.998990) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/remove-random/insert-ascending/33911` | 30 | 4874412.000 | 9016.000 | 4030593.000 | 9636.500 | 0.826742 | 0.825527–0.827551 | not-applicable | 0.825540 | 0.999548 (0.998364–1.002547) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/remove-random/insert-random/33911` | 30 | 4864456.500 | 8685.000 | 3907916.000 | 9924.500 | 0.804737 | 0.803375–0.805339 | not-applicable | 0.800822 | 1.000412 (0.998198–1.002252) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/remove-sequential/insert-ascending/33911` | 30 | 1538347.000 | 13765.000 | 3652822.500 | 22905.500 | 2.377682 | 2.358315–2.393262 | not-applicable | 2.351394 | 1.002571 (0.999722–1.006830) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/remove-sequential/insert-random/33911` | 30 | 4873597.500 | 8274.500 | 3877955.000 | 9770.500 | 0.795352 | 0.793742–0.797156 | not-applicable | 0.792381 | 1.000723 (0.998792–1.003102) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/insert/random` | 30 | 23695.500 | 2080.500 | 28200.000 | 3504.500 | 1.177741 | 1.086440–1.225080 | not-applicable | 1.144285 | 1.062142 (1.023132–1.161972) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/random/contains-key` | 30 | 174617.000 | 6155.000 | 293113.500 | 14930.500 | 1.651310 | 1.613860–1.726553 | not-applicable | 1.651179 | 0.996551 (0.981791–1.164147) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/random/get` | 30 | 184172.000 | 6320.000 | 294528.000 | 15779.000 | 1.579247 | 1.548690–1.656385 | not-applicable | 1.571127 | 1.000192 (0.994954–1.158178) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/random/get-value` | 30 | 189063.000 | 7541.000 | 304248.000 | 13044.000 | 1.629043 | 1.561802–1.653324 | not-applicable | 1.601231 | 1.000527 (0.995280–1.156108) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/sequential/contains-key` | 30 | 110016.500 | 4660.000 | 191322.500 | 5340.500 | 1.730329 | 1.704251–1.781034 | not-applicable | 1.790399 | 1.005107 (0.996718–1.131843) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/sequential/get` | 30 | 115381.500 | 2295.000 | 188527.000 | 3864.500 | 1.638188 | 1.626235–1.665849 | not-applicable | 1.638238 | 1.000983 (0.994641–1.137164) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/sequential/get-value` | 30 | 117386.000 | 2714.000 | 188642.500 | 6750.500 | 1.585714 | 1.571866–1.607481 | not-applicable | 1.614781 | 1.002973 (0.992087–1.157398) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/skewed-hot/contains-key` | 30 | 91136.000 | 5585.000 | 142607.000 | 10160.500 | 1.559144 | 1.507812–1.651556 | not-applicable | 1.601289 | 0.998093 (0.992889–1.132196) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/skewed-hot/get` | 30 | 96326.000 | 5715.000 | 145171.500 | 11805.000 | 1.477200 | 1.447783–1.580814 | not-applicable | 1.524937 | 1.007569 (0.998724–1.141924) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/skewed-hot/get-value` | 30 | 97731.000 | 5555.000 | 148377.000 | 10530.500 | 1.480630 | 1.427204–1.593074 | not-applicable | 1.442292 | 1.008205 (1.002744–1.132994) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-miss/random/contains-key` | 30 | 191282.500 | 6750.500 | 312459.000 | 14976.000 | 1.624699 | 1.569256–1.682719 | not-applicable | 1.599873 | 0.997718 (0.990810–1.143869) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-miss/random/get` | 30 | 201003.000 | 6261.000 | 312519.000 | 15800.500 | 1.551359 | 1.516407–1.608775 | not-applicable | 1.569326 | 0.999814 (0.986560–1.135704) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/remove/random` | 30 | 31525.500 | 3340.500 | 34280.000 | 7120.500 | 1.126202 | 0.916116–1.278334 | not-applicable | 1.166787 | 1.000019 (0.961226–1.143101) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/update/random` | 30 | 56715.500 | 5425.000 | 74610.500 | 7980.500 | 1.285938 | 1.205527–1.511198 | not-applicable | 1.329077 | 1.014202 (0.998929–1.071667) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/insert/random` | 30 | 22565.000 | 2325.000 | 26255.000 | 3865.000 | 1.194251 | 1.057815–1.236999 | not-applicable | 1.239608 | 0.979708 (0.957545–1.029838) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/random/contains-key` | 30 | 165237.000 | 8745.000 | 298958.000 | 14305.000 | 1.820267 | 1.748036–1.860811 | not-applicable | 1.882339 | 1.013513 (0.954114–1.166385) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/random/get` | 30 | 170417.000 | 7430.000 | 299364.000 | 14135.500 | 1.747004 | 1.691679–1.817536 | not-applicable | 1.785993 | 1.021436 (0.958734–1.147355) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/random/get-value` | 30 | 164786.500 | 8300.000 | 303578.000 | 17654.500 | 1.866407 | 1.764354–1.900968 | not-applicable | 1.877005 | 0.986537 (0.931099–1.176865) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/sequential/contains-key` | 30 | 101766.500 | 3660.000 | 187182.000 | 9030.000 | 1.813781 | 1.781159–1.846403 | not-applicable | 1.842144 | 1.038262 (0.987221–1.205762) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/sequential/get` | 30 | 107481.500 | 5475.500 | 185377.000 | 7780.000 | 1.731592 | 1.676685–1.795157 | not-applicable | 1.779757 | 1.034179 (0.965027–1.140767) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/sequential/get-value` | 30 | 98821.000 | 2780.000 | 176607.000 | 11445.500 | 1.727447 | 1.679217–1.767895 | not-applicable | 1.686901 | 1.056611 (0.982926–1.169879) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/skewed-hot/contains-key` | 30 | 87746.000 | 5130.000 | 146317.000 | 9785.000 | 1.662497 | 1.624573–1.715975 | not-applicable | 1.746514 | 0.998763 (0.899677–1.071183) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/skewed-hot/get` | 30 | 93176.000 | 7390.000 | 147021.500 | 9950.000 | 1.606557 | 1.541062–1.689115 | not-applicable | 1.663937 | 0.990626 (0.944344–1.140004) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/skewed-hot/get-value` | 30 | 89241.000 | 4285.000 | 149282.000 | 11770.500 | 1.655112 | 1.633201–1.731650 | not-applicable | 1.790469 | 1.002162 (0.951742–1.141023) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-miss/random/contains-key` | 30 | 179627.000 | 5285.000 | 322348.500 | 12200.000 | 1.771718 | 1.739409–1.844969 | not-applicable | 1.844924 | 1.007611 (0.954904–1.138036) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-miss/random/get` | 30 | 187077.500 | 8485.500 | 324123.500 | 12994.500 | 1.691517 | 1.669962–1.774660 | not-applicable | 1.791146 | 1.008604 (0.954657–1.139992) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/remove/random` | 30 | 29300.500 | 3310.000 | 36921.000 | 5415.000 | 1.275406 | 1.105793–1.445033 | not-applicable | 1.410137 | 0.999358 (0.910635–1.199223) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/update/random` | 30 | 56890.500 | 3994.500 | 74211.000 | 6265.000 | 1.286686 | 1.159629–1.370112 | not-applicable | 1.333477 | 0.999941 (0.967532–1.206704) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/insert/random` | 30 | 22365.000 | 2305.500 | 27195.500 | 2685.000 | 1.184426 | 1.168726–1.192320 | not-applicable | 1.189235 | 1.012269 (0.996549–1.094493) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/random/contains-key` | 30 | 174742.000 | 13625.000 | 249903.000 | 14650.000 | 1.406768 | 1.368670–1.536498 | not-applicable | 1.423021 | 0.997020 (0.986770–1.134032) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/random/get` | 30 | 171282.000 | 13885.000 | 246463.000 | 16050.500 | 1.415495 | 1.362891–1.548505 | not-applicable | 1.445973 | 1.001744 (0.996331–1.032965) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/random/get-value` | 30 | 183512.000 | 15320.000 | 260993.000 | 19005.000 | 1.396721 | 1.323686–1.534019 | not-applicable | 1.410873 | 1.000550 (0.994889–1.119916) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/sequential/contains-key` | 30 | 124941.000 | 11915.000 | 169962.000 | 18640.000 | 1.296584 | 1.213810–1.473641 | not-applicable | 1.353196 | 1.032427 (1.013904–1.163830) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/sequential/get` | 30 | 123461.500 | 8290.500 | 172612.000 | 15085.000 | 1.360407 | 1.277723–1.491757 | not-applicable | 1.357628 | 1.009351 (1.004991–1.141233) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/sequential/get-value` | 30 | 124766.500 | 7580.500 | 171807.000 | 5905.000 | 1.384539 | 1.357468–1.460843 | not-applicable | 1.403399 | 0.997914 (0.993694–1.138259) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/skewed-hot/contains-key` | 30 | 86961.000 | 8940.000 | 126266.000 | 11279.500 | 1.428659 | 1.339549–1.568875 | not-applicable | 1.432992 | 1.017721 (0.994866–1.140352) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/skewed-hot/get` | 30 | 88226.000 | 9035.000 | 120862.000 | 12766.000 | 1.381694 | 1.271235–1.517999 | not-applicable | 1.363611 | 1.001026 (0.994941–1.183755) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/skewed-hot/get-value` | 30 | 91502.000 | 8770.000 | 122766.500 | 12615.500 | 1.303692 | 1.232491–1.456902 | not-applicable | 1.314145 | 1.006230 (1.004284–1.187724) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-miss/random/contains-key` | 30 | 178622.000 | 15670.000 | 271238.000 | 13980.000 | 1.525901 | 1.465752–1.645453 | not-applicable | 1.497135 | 1.010772 (0.998554–1.134394) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-miss/random/get` | 30 | 174917.000 | 13700.000 | 262628.000 | 15005.000 | 1.517338 | 1.428025–1.614517 | not-applicable | 1.446136 | 1.000281 (0.992065–1.161743) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/remove/random` | 30 | 29345.000 | 2835.000 | 37290.500 | 4645.500 | 1.210624 | 1.156850–1.245127 | not-applicable | 1.221890 | 1.002896 (0.995438–1.143196) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/update/random` | 30 | 52410.500 | 6909.500 | 66905.500 | 7330.000 | 1.181719 | 1.144310–1.516363 | not-applicable | 1.178626 | 1.012139 (1.001145–1.091914) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/insert/random` | 30 | 21070.000 | 2629.500 | 24685.000 | 2610.000 | 1.184043 | 1.173617–1.190080 | not-applicable | 1.185755 | 1.013237 (1.006108–1.142573) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/random/contains-key` | 30 | 164097.000 | 10160.000 | 235653.000 | 11750.500 | 1.417039 | 1.374450–1.524140 | not-applicable | 1.421806 | 1.004985 (0.996080–1.139595) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/random/get` | 30 | 167842.000 | 10620.000 | 240902.500 | 11560.000 | 1.441600 | 1.385649–1.521982 | not-applicable | 1.432780 | 0.998739 (0.993087–1.151298) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/random/get-value` | 30 | 163912.000 | 10265.500 | 241383.000 | 13185.000 | 1.451773 | 1.397167–1.532497 | not-applicable | 1.475413 | 1.008249 (1.000775–1.097638) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/sequential/contains-key` | 30 | 113531.500 | 5265.000 | 155407.000 | 7570.000 | 1.341468 | 1.309463–1.401365 | not-applicable | 1.356457 | 1.011975 (1.002272–1.143590) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/sequential/get` | 30 | 116186.000 | 8085.000 | 155667.000 | 11970.000 | 1.343838 | 1.267798–1.408418 | not-applicable | 1.308262 | 1.013489 (1.003087–1.189391) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/sequential/get-value` | 30 | 114006.500 | 8485.000 | 157307.000 | 5165.000 | 1.352081 | 1.333260–1.469027 | not-applicable | 1.400997 | 1.004246 (1.000126–1.139849) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/skewed-hot/contains-key` | 30 | 87291.000 | 8095.000 | 117881.500 | 11295.500 | 1.400977 | 1.269289–1.487535 | not-applicable | 1.401405 | 1.000239 (0.992393–1.139526) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/skewed-hot/get` | 30 | 88436.000 | 9345.000 | 124281.500 | 11415.500 | 1.369954 | 1.332461–1.572674 | not-applicable | 1.417693 | 1.001780 (0.995511–1.141944) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/skewed-hot/get-value` | 30 | 87796.000 | 9095.500 | 121066.500 | 11145.500 | 1.372468 | 1.287881–1.527107 | not-applicable | 1.380003 | 1.004428 (0.999103–1.121807) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-miss/random/contains-key` | 30 | 169217.000 | 11805.000 | 253893.000 | 11150.000 | 1.477036 | 1.438513–1.594323 | not-applicable | 1.484824 | 1.006238 (1.001095–1.103240) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-miss/random/get` | 30 | 173762.000 | 11530.000 | 261198.000 | 11210.000 | 1.495263 | 1.444722–1.589734 | not-applicable | 1.467711 | 1.003450 (0.995134–1.126419) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/remove/random` | 30 | 26095.000 | 2905.000 | 34875.500 | 4520.000 | 1.279987 | 1.237328–1.300752 | not-applicable | 1.296911 | 1.001965 (0.993466–1.217612) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/update/random` | 30 | 49545.500 | 2644.500 | 61245.500 | 4994.500 | 1.232836 | 1.220832–1.263068 | not-applicable | 1.268425 | 0.999354 (0.988341–1.090706) |
| layout | `btree/layout/set/key-32-bytes/working-set/33911/insert/random` | 30 | 15425.000 | 2715.000 | 22290.000 | 2800.500 | 1.468581 | 1.412347–1.555948 | not-applicable | 1.460289 | 1.029033 (1.010398–1.148787) |
| layout | `btree/layout/set/key-32-bytes/working-set/33911/lookup-hit/random` | 30 | 168897.000 | 9495.000 | 294718.000 | 14015.000 | 1.726546 | 1.649264–1.780271 | not-applicable | 1.734581 | 1.042162 (1.017832–1.113404) |
| layout | `btree/layout/set/key-32-bytes/working-set/33911/lookup-hit/sequential` | 30 | 106161.000 | 5330.000 | 172417.000 | 3975.500 | 1.686669 | 1.662986–1.706221 | not-applicable | 1.660707 | 1.007173 (0.999914–1.142988) |
| layout | `btree/layout/set/key-32-bytes/working-set/33911/lookup-hit/skewed-hot` | 30 | 89226.000 | 5450.000 | 152232.000 | 9401.000 | 1.693562 | 1.633055–1.719528 | not-applicable | 1.626580 | 1.065035 (1.017569–1.179496) |
| layout | `btree/layout/set/key-32-bytes/working-set/33911/lookup-miss/random` | 30 | 189047.000 | 5435.000 | 307698.500 | 16324.500 | 1.589683 | 1.574565–1.637107 | not-applicable | 1.625659 | 0.996411 (0.986020–1.126874) |
| layout | `btree/layout/set/key-32-bytes/working-set/33911/remove/random` | 30 | 27500.000 | 3360.500 | 33155.500 | 8840.000 | 1.356094 | 0.982543–1.471311 | not-applicable | 1.401026 | 1.020877 (0.977732–1.049043) |
| layout | `btree/layout/set/key-32-bytes/working-set/33911/update/random` | 30 | 49230.000 | 5180.500 | 66010.500 | 7370.000 | 1.370133 | 1.181591–1.552289 | not-applicable | 1.337707 | 1.039329 (0.994593–1.211858) |
| layout | `btree/layout/set/key-4-bytes/working-set/33911/insert/random` | 30 | 19810.500 | 1915.500 | 23400.000 | 2570.000 | 1.189854 | 1.176729–1.209437 | not-applicable | 1.195705 | 1.009078 (0.991809–1.152568) |
| layout | `btree/layout/set/key-4-bytes/working-set/33911/lookup-hit/random` | 30 | 164692.000 | 5245.500 | 246498.000 | 6330.500 | 1.493051 | 1.478833–1.501345 | not-applicable | 1.485198 | 1.012690 (1.000738–1.138313) |
| layout | `btree/layout/set/key-4-bytes/working-set/33911/lookup-hit/sequential` | 30 | 119986.500 | 4855.500 | 160747.000 | 4490.000 | 1.360179 | 1.338726–1.377592 | not-applicable | 1.371283 | 1.009327 (1.000161–1.114584) |
| layout | `btree/layout/set/key-4-bytes/working-set/33911/lookup-hit/skewed-hot` | 30 | 97071.500 | 2755.500 | 144187.000 | 6980.500 | 1.472244 | 1.450338–1.486097 | not-applicable | 1.475564 | 1.005309 (1.001268–1.120492) |
| layout | `btree/layout/set/key-4-bytes/working-set/33911/lookup-miss/random` | 30 | 167666.500 | 4030.000 | 258953.000 | 8070.000 | 1.542872 | 1.537725–1.553731 | not-applicable | 1.541068 | 1.005196 (0.998987–1.132773) |
| layout | `btree/layout/set/key-4-bytes/working-set/33911/remove/random` | 30 | 24650.000 | 1994.500 | 25385.500 | 6185.500 | 0.943133 | 0.875118–1.180504 | not-applicable | 0.869861 | 1.262179 (1.029429–1.282884) |
| layout | `btree/layout/set/key-4-bytes/working-set/33911/update/random` | 30 | 46680.500 | 1569.500 | 58745.000 | 2814.000 | 1.256500 | 1.245880–1.265177 | not-applicable | 1.238829 | 1.009347 (1.003792–1.135729) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/insert-ascending/33911` | 30 | 1103933.000 | 15235.500 | 1123743.500 | 3654.500 | 1.019511 | 1.011006–1.028621 | not-applicable | 1.013583 | 0.997806 (0.992841–1.000789) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/insert-random/33911` | 30 | 2056393.500 | 11521.000 | 2983979.500 | 14860.000 | 1.451286 | 1.440517–1.458518 | not-applicable | 1.430673 | 1.005801 (0.983857–1.021386) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/random/insert-ascending/items-33911/queries-4096` | 30 | 187702.500 | 895.000 | 300034.000 | 7699.000 | 1.600049 | 1.564127–1.622727 | not-applicable | 1.594825 | 1.012318 (0.996353–1.020741) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/random/insert-random/items-33911/queries-4096` | 30 | 186552.000 | 1369.500 | 296434.000 | 3595.000 | 1.586247 | 1.566843–1.613058 | not-applicable | 1.590065 | 0.995784 (0.980914–1.005542) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/sequential/insert-ascending/items-33911/queries-4096` | 30 | 112832.000 | 700.000 | 178382.000 | 4435.500 | 1.575390 | 1.529979–1.591866 | not-applicable | 1.567932 | 0.998962 (0.993752–1.007945) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/sequential/insert-random/items-33911/queries-4096` | 30 | 113161.000 | 700.000 | 183017.000 | 2555.000 | 1.607220 | 1.592603–1.622980 | not-applicable | 1.614801 | 0.995776 (0.978876–1.003714) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/skewed-hot/insert-ascending/items-33911/queries-4096` | 30 | 96516.000 | 1140.000 | 142816.500 | 5425.000 | 1.493061 | 1.418276–1.503571 | not-applicable | 1.440612 | 1.001131 (0.994259–1.003937) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/skewed-hot/insert-random/items-33911/queries-4096` | 30 | 97171.000 | 1210.000 | 147616.500 | 2314.500 | 1.510734 | 1.496548–1.542436 | not-applicable | 1.521359 | 0.997416 (0.987819–1.023369) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-miss/ascending/items-33911/queries-4096` | 30 | 129611.000 | 580.000 | 194367.000 | 1815.000 | 1.502505 | 1.493561–1.513021 | not-applicable | 1.522065 | 0.991482 (0.980492–1.003282) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-miss/random/items-33911/queries-4096` | 30 | 129911.500 | 914.500 | 201007.500 | 2495.000 | 1.544377 | 1.537102–1.556216 | not-applicable | 1.538993 | 1.001810 (0.996956–1.003077) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/remove-random/insert-ascending/33911` | 30 | 2043564.500 | 11245.000 | 3322593.500 | 36196.000 | 1.616513 | 1.602056–1.632456 | not-applicable | 1.626206 | 0.998646 (0.991255–1.001499) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/remove-random/insert-random/33911` | 30 | 2045009.500 | 9449.000 | 3118101.000 | 19031.000 | 1.523765 | 1.516531–1.530315 | not-applicable | 1.525295 | 0.996883 (0.991182–0.999640) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/remove-sequential/insert-ascending/33911` | 30 | 1019102.000 | 6635.500 | 1124503.500 | 10510.500 | 1.100263 | 1.090672–1.107950 | not-applicable | 1.095161 | 0.995395 (0.980324–1.006787) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/remove-sequential/insert-random/33911` | 30 | 2049779.000 | 8865.500 | 3095666.500 | 23599.500 | 1.508246 | 1.487098–1.517815 | not-applicable | 1.510941 | 0.994500 (0.986807–1.001355) |
| standard | `btree/working-set/insert/ascending/33911` | 30 | 1055422.000 | 8595.000 | 897280.500 | 25860.500 | 0.847627 | 0.833589–0.884719 | not-applicable | 0.827715 | 1.013371 (1.006278–1.042725) |
| standard | `btree/working-set/insert/random/33911` | 30 | 1777246.000 | 8375.000 | 2368213.000 | 11866.000 | 1.327730 | 1.323872–1.332584 | not-applicable | 1.306728 | 1.013154 (1.008766–1.015725) |
| standard | `btree/working-set/insert/reverse/33911` | 30 | 586242.000 | 8135.000 | 657308.000 | 16731.000 | 1.127295 | 1.111537–1.159134 | not-applicable | 1.112238 | 1.013262 (0.992131–1.036524) |
| standard | `btree/working-set/lookup-hit/random/items-33911/queries-4096` | 30 | 166676.500 | 3114.500 | 258563.000 | 4990.000 | 1.563516 | 1.507650–1.625709 | not-applicable | 1.567659 | 1.007141 (1.003454–1.010876) |
| standard | `btree/working-set/lookup-hit/sequential/items-33911/queries-4096` | 30 | 115816.500 | 764.500 | 164017.000 | 1205.000 | 1.416012 | 1.405696–1.424630 | not-applicable | 1.407534 | 1.014414 (1.003401–1.019085) |
| standard | `btree/working-set/lookup-hit/skewed-hot/items-33911/queries-4096` | 30 | 93371.000 | 1025.000 | 142087.000 | 1305.500 | 1.536813 | 1.530415–1.549928 | not-applicable | 1.536801 | 1.000813 (0.997917–1.002408) |
| standard | `btree/working-set/lookup-miss/sequential/items-33911/queries-4096` | 30 | 119396.000 | 1505.000 | 179422.000 | 3619.500 | 1.530546 | 1.470134–1.545659 | not-applicable | 1.472785 | 1.005188 (1.001420–1.009270) |
| standard | `btree/working-set/remove-random/33911` | 30 | 2006633.500 | 12700.500 | 2537125.000 | 10758.500 | 1.264507 | 1.258584–1.266874 | not-applicable | 1.260686 | 1.003576 (1.000763–1.006271) |
| standard | `btree/working-set/remove-sequential/33911` | 30 | 468160.000 | 2830.000 | 631338.000 | 5254.500 | 1.350589 | 1.337413–1.360776 | not-applicable | 1.352395 | 1.003738 (0.957370–1.016435) |

复现：`python3 scripts/bench-tree.py --tree btree --baseline-commit 79702c781dd89964849a9eaa4a8e13c77944be3e --working-set small --part all --seed 0x4a6f792120261209`。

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
