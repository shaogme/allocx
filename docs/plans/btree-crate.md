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

Candidate source fingerprint `d351a33b203e4f54d152229a8b1d4250f04dc0d31cd4d90f5d875e36d67e4478`；baseline source fingerprint `d351a33b203e4f54d152229a8b1d4250f04dc0d31cd4d90f5d875e36d67e4478`；benchmark fingerprint `7301fa12351ad86e24ce96875c5b2135741a6204099216c8a8f0c43b50dc639f`；measurement fingerprint `16aa22a541bcf3e69a1f113e08f2fac5faf91556d7de59e815348152f5812b76`。基线提交：`d5e63628c1984741ece71b37b71b83ce06b39478`。原始日志、预检 profile、冻结 workload plan 和 JSON 摘要保存在 `/tmp/allocx-tree-20261214T195406Z`。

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
| standard | `btree-api/map/clear/33911` | 30 | 227859.500 | 560.000 | 47295.000 | 465.000 | 0.207451 | 0.205945–0.207950 | not-applicable | 0.207572 | 0.980484 (0.897634–0.990266) |
| standard | `btree-api/map/clone/33911` | 30 | 54970.000 | 435.000 | 56865.000 | 615.000 | 1.034400 | 1.024894–1.050586 | not-applicable | 1.033375 | 1.008898 (0.874640–1.023129) |
| standard | `btree-api/map/get-mut/33911` | 30 | 676248.000 | 3205.500 | 582484.000 | 2215.500 | 0.861410 | 0.859462–0.865054 | not-applicable | 0.859454 | 1.000028 (0.869037–1.005865) |
| standard | `btree-api/map/iterate-interleaved-ends/33911` | 30 | 28400.000 | 125.000 | 37344.500 | 115.000 | 1.314153 | 1.309012–1.318037 | not-applicable | 1.327045 | 0.992462 (0.885342–0.998139) |
| standard | `btree-api/map/iterate-nth-back/33911` | 30 | 12248.167 | 30.167 | 4715.000 | 46.666 | 0.385056 | 0.380893–0.387769 | not-applicable | 0.384806 | 0.977950 (0.881000–0.993605) |
| standard | `btree-api/map/iterate-nth/33911` | 30 | 10998.333 | 60.000 | 4563.333 | 26.666 | 0.413963 | 0.412017–0.415842 | not-applicable | 0.413590 | 0.983074 (0.883060–1.000733) |
| standard | `btree-api/map/iterate/33911` | 30 | 24870.000 | 80.000 | 18865.000 | 145.000 | 0.758898 | 0.756260–0.763124 | not-applicable | 0.761907 | 0.992906 (0.890819–1.000537) |
| standard | `btree-api/map/pop-first/33911` | 30 | 502658.500 | 2580.000 | 355184.500 | 4404.500 | 0.700176 | 0.696291–0.714846 | not-applicable | 0.691733 | 0.965643 (0.873804–0.993134) |
| standard | `btree-api/map/pop-last/33911` | 30 | 504203.500 | 3984.500 | 296989.500 | 2089.500 | 0.592825 | 0.585894–0.595554 | not-applicable | 0.552281 | 0.991909 (0.834729–0.998942) |
| standard | `btree-api/map/range-hit/33911` | 30 | 15525.000 | 80.000 | 13540.000 | 50.000 | 0.874758 | 0.870698–0.877239 | not-applicable | 0.872207 | 0.985200 (0.877742–1.003339) |
| standard | `btree-api/map/range-miss/33911` | 30 | 37.917 | 3.706 | 58.782 | 1.837 | 1.748945 | 1.577773–1.889865 | not-applicable | 1.557221 | 1.004119 (0.890318–1.022548) |
| standard | `btree-api/map/range-nth-back/33911` | 30 | 6826.250 | 28.875 | 2707.500 | 18.875 | 0.395518 | 0.393250–0.399192 | not-applicable | 0.391229 | 0.961087 (0.941850–0.991026) |
| standard | `btree-api/map/range-nth/33911` | 30 | 7768.500 | 18.500 | 2672.500 | 27.500 | 0.343720 | 0.342199–0.346000 | not-applicable | 0.341086 | 0.984579 (0.826605–0.994405) |
| standard | `btree-api/set/iterate-interleaved-ends/33911` | 30 | 22374.500 | 344.500 | 33939.500 | 205.500 | 1.501690 | 1.370958–1.513362 | not-applicable | 1.492089 | 1.006119 (1.002974–1.010986) |
| standard | `btree-api/set/iterate-nth-back/33911` | 30 | 17651.666 | 28.334 | 4198.334 | 46.666 | 0.237474 | 0.231253–0.239309 | not-applicable | 0.221101 | 1.034802 (1.016345–1.054440) |
| standard | `btree-api/set/iterate-nth/33911` | 30 | 10211.500 | 41.667 | 4523.334 | 43.333 | 0.440718 | 0.427950–0.444447 | not-applicable | 0.428649 | 1.023412 (1.019282–1.025908) |
| standard | `btree-api/set/iterate/33911` | 30 | 24665.000 | 95.000 | 17010.000 | 175.000 | 0.688511 | 0.685892–0.695735 | not-applicable | 0.685256 | 1.011224 (0.997051–1.022041) |
| standard | `btree-api/set/pop-first/33911` | 30 | 389319.000 | 6065.000 | 247239.500 | 3730.000 | 0.633670 | 0.627705–0.640805 | not-applicable | 0.626761 | 0.979185 (0.909862–1.020873) |
| standard | `btree-api/set/pop-last/33911` | 30 | 394384.000 | 3045.000 | 226175.000 | 2080.000 | 0.569384 | 0.568176–0.576552 | not-applicable | 0.575231 | 0.980496 (0.885610–0.998973) |
| standard | `btree-api/set/range-hit/33911` | 30 | 9708.334 | 51.667 | 4295.000 | 60.000 | 0.437784 | 0.431456–0.443249 | not-applicable | 0.434439 | 0.940997 (0.868721–1.027040) |
| standard | `btree-api/set/range-miss/33911` | 30 | 31.666 | 0.952 | 54.921 | 2.064 | 1.747235 | 1.708860–1.778064 | not-applicable | 1.766032 | 0.965773 (0.938417–0.984682) |
| standard | `btree-api/set/range-nth-back/33911` | 30 | 6955.000 | 32.625 | 2390.000 | 20.000 | 0.343099 | 0.341146–0.344803 | not-applicable | 0.339278 | 1.002133 (0.908328–1.012279) |
| standard | `btree-api/set/range-nth/33911` | 30 | 7763.750 | 25.000 | 2368.750 | 31.250 | 0.302435 | 0.300338–0.305399 | not-applicable | 0.309201 | 0.960058 (0.883498–0.995686) |
| standard | `btree-set/working-set/insert/ascending/33911` | 30 | 932268.000 | 7634.500 | 785623.500 | 2726.000 | 0.842608 | 0.838423–0.847312 | not-applicable | 0.842853 | 0.795756 (0.789434–0.907846) |
| standard | `btree-set/working-set/insert/random/33911` | 30 | 1647645.500 | 13255.000 | 2226514.500 | 12890.000 | 1.343159 | 1.334466–1.359376 | not-applicable | 1.337104 | 0.794382 (0.787042–0.902579) |
| standard | `btree-set/working-set/insert/reverse/33911` | 30 | 575623.000 | 4105.000 | 583378.500 | 7840.000 | 1.011008 | 1.004915–1.020381 | not-applicable | 1.021085 | 0.809326 (0.804252–0.885342) |
| standard | `btree-set/working-set/lookup-hit/random/items-33911/queries-4096` | 30 | 158944.500 | 3340.500 | 122289.500 | 2004.500 | 0.768313 | 0.755687–0.788086 | not-applicable | 0.790752 | 0.775550 (0.767565–0.899281) |
| standard | `btree-set/working-set/lookup-hit/sequential/items-33911/queries-4096` | 30 | 114449.500 | 1459.500 | 84535.000 | 2475.000 | 0.741836 | 0.714386–0.751098 | not-applicable | 0.729203 | 0.786162 (0.774729–0.910262) |
| standard | `btree-set/working-set/lookup-hit/skewed-hot/items-33911/queries-4096` | 30 | 92219.000 | 4309.500 | 103025.000 | 540.000 | 1.120849 | 1.098851–1.162455 | not-applicable | 1.150069 | 0.783716 (0.780718–0.880639) |
| standard | `btree-set/working-set/lookup-miss/sequential/items-33911/queries-4096` | 30 | 115375.000 | 1775.000 | 80265.000 | 700.500 | 0.696710 | 0.686795–0.702181 | not-applicable | 0.701745 | 0.789246 (0.785453–0.894389) |
| standard | `btree-set/working-set/remove-random/33911` | 30 | 1589586.000 | 8015.000 | 2327409.500 | 8815.000 | 1.466625 | 1.461316–1.472451 | not-applicable | 1.466612 | 0.787342 (0.784370–0.890927) |
| standard | `btree-set/working-set/remove-sequential/33911` | 30 | 405609.000 | 5360.000 | 537913.500 | 6304.500 | 1.330366 | 1.319322–1.339099 | not-applicable | 1.318627 | 0.821628 (0.811914–0.910161) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/insert-ascending/33911` | 30 | 6518758.500 | 11659.500 | 2949077.500 | 9435.000 | 0.451683 | 0.450210–0.454272 | not-applicable | 0.452349 | 0.994364 (0.888097–1.000736) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/insert-random/33911` | 30 | 4874942.500 | 7229.500 | 3881745.000 | 6500.000 | 0.797004 | 0.795669–0.799240 | not-applicable | 0.796484 | 0.999159 (0.891390–1.002823) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/random/insert-ascending/items-33911/queries-4096` | 30 | 558198.500 | 7115.500 | 352229.000 | 6465.000 | 0.618295 | 0.612632–0.640101 | not-applicable | 0.617851 | 1.000135 (0.891097–1.001999) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/random/insert-random/items-33911/queries-4096` | 30 | 559523.500 | 5479.500 | 359954.500 | 5295.000 | 0.633649 | 0.627523–0.651849 | not-applicable | 0.632850 | 0.999926 (0.886372–1.003847) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/sequential/insert-ascending/items-33911/queries-4096` | 30 | 520038.500 | 4335.500 | 334194.000 | 6385.000 | 0.637731 | 0.619028–0.647057 | not-applicable | 0.637707 | 0.998158 (0.808884–1.002363) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/sequential/insert-random/items-33911/queries-4096` | 30 | 520888.500 | 4529.500 | 338170.000 | 7004.500 | 0.642412 | 0.637197–0.658749 | not-applicable | 0.650273 | 0.998167 (0.891835–1.006757) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/skewed-hot/insert-ascending/items-33911/queries-4096` | 30 | 330899.000 | 1485.000 | 311219.000 | 214.500 | 0.940474 | 0.936822–0.943432 | not-applicable | 0.937770 | 1.000145 (0.888528–1.000434) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/skewed-hot/insert-random/items-33911/queries-4096` | 30 | 336099.000 | 2395.000 | 338549.500 | 510.500 | 1.010357 | 1.002756–1.012930 | not-applicable | 1.008330 | 0.998302 (0.893191–0.999854) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-miss/ascending/items-33911/queries-4096` | 30 | 539179.000 | 3140.000 | 352204.000 | 8150.000 | 0.645294 | 0.637660–0.661421 | not-applicable | 0.645119 | 0.999110 (0.804914–1.000994) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/lookup-miss/random/items-33911/queries-4096` | 30 | 539118.500 | 2944.500 | 362584.000 | 8845.000 | 0.666041 | 0.651531–0.674806 | not-applicable | 0.657490 | 0.998003 (0.868409–1.000056) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/remove-random/insert-ascending/33911` | 30 | 4854288.000 | 9715.000 | 3992865.000 | 8405.000 | 0.822892 | 0.821071–0.827394 | not-applicable | 0.821056 | 1.002060 (0.877970–1.006924) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/remove-random/insert-random/33911` | 30 | 4855958.000 | 9635.000 | 3875615.500 | 7310.000 | 0.797474 | 0.796593–0.798543 | not-applicable | 0.797979 | 0.997324 (0.878672–1.000116) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/remove-sequential/insert-ascending/33911` | 30 | 1576106.000 | 30710.000 | 3490256.500 | 24176.000 | 2.225678 | 2.188608–2.252742 | not-applicable | 2.198488 | 0.999932 (0.883176–1.011204) |
| standard | `btree/costly-ord/key-4-bytes/value-32-bytes/remove-sequential/insert-random/33911` | 30 | 4861143.500 | 10445.500 | 3842405.500 | 8155.000 | 0.790653 | 0.789847–0.793381 | not-applicable | 0.789652 | 0.994859 (0.880964–0.998869) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/insert/random` | 30 | 22140.000 | 975.000 | 27240.000 | 1605.000 | 1.240552 | 1.172657–1.283910 | not-applicable | 1.193744 | 1.009063 (0.934012–1.025651) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/random/contains-key` | 30 | 156800.000 | 2850.000 | 156080.000 | 6679.500 | 0.950586 | 0.930237–1.002962 | not-applicable | 0.962995 | 0.988710 (0.863029–0.997334) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/random/get` | 30 | 157085.000 | 2355.000 | 154074.500 | 4835.000 | 0.948769 | 0.937843–0.974580 | not-applicable | 0.963546 | 0.988290 (0.858642–0.994963) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/random/get-value` | 30 | 163139.000 | 3590.000 | 171185.000 | 2865.000 | 1.021580 | 0.998670–1.058851 | not-applicable | 1.014310 | 0.989418 (0.851037–1.002120) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/sequential/contains-key` | 30 | 98105.000 | 2845.000 | 103294.500 | 3004.500 | 1.028270 | 0.992657–1.081346 | not-applicable | 0.954672 | 1.001882 (0.932076–1.013331) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/sequential/get` | 30 | 94935.000 | 2235.000 | 100185.000 | 2070.000 | 1.054261 | 1.027978–1.074125 | not-applicable | 1.050885 | 0.997741 (0.881203–1.003339) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/sequential/get-value` | 30 | 100490.000 | 1775.000 | 110949.000 | 2155.000 | 1.115084 | 1.097555–1.126793 | not-applicable | 1.100604 | 1.001317 (0.861179–1.025392) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/skewed-hot/contains-key` | 30 | 78424.500 | 2060.000 | 110055.000 | 1070.000 | 1.378185 | 1.341660–1.409736 | not-applicable | 1.410679 | 0.968553 (0.852342–0.998088) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/skewed-hot/get` | 30 | 78789.000 | 2584.500 | 109504.500 | 1190.000 | 1.374851 | 1.338012–1.404701 | not-applicable | 1.429863 | 0.989390 (0.876399–0.990570) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-hit/skewed-hot/get-value` | 30 | 85034.500 | 1430.500 | 119849.500 | 1515.500 | 1.409981 | 1.389098–1.425227 | not-applicable | 1.397329 | 0.990897 (0.838857–0.997536) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-miss/random/contains-key` | 30 | 172730.000 | 2624.000 | 112384.500 | 4249.500 | 0.619998 | 0.616097–0.655313 | not-applicable | 0.631624 | 0.984651 (0.886914–0.990983) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/lookup-miss/random/get` | 30 | 172385.000 | 2790.000 | 111119.000 | 2760.000 | 0.625815 | 0.617977–0.662749 | not-applicable | 0.624652 | 0.987822 (0.884440–0.996216) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/remove/random` | 30 | 29450.000 | 1455.000 | 36064.500 | 5245.000 | 1.282202 | 1.025537–1.377619 | not-applicable | 1.152864 | 0.976258 (0.942959–1.011434) |
| layout | `btree/layout/map/key-32-bytes/value-32-bytes/working-set/33911/update/random` | 30 | 55289.500 | 4355.000 | 72335.000 | 4665.000 | 1.329314 | 1.223559–1.485444 | not-applicable | 1.362187 | 0.970627 (0.861419–0.987186) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/insert/random` | 30 | 21525.000 | 1025.000 | 24515.000 | 1335.000 | 1.175592 | 1.092638–1.193865 | not-applicable | 1.154563 | 1.006863 (0.905878–1.008920) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/random/contains-key` | 30 | 154229.000 | 3535.000 | 155184.500 | 3699.500 | 0.980698 | 0.955808–1.018292 | not-applicable | 0.964798 | 0.996255 (0.915751–1.002506) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/random/get` | 30 | 155505.000 | 4430.500 | 153085.000 | 4735.500 | 0.952403 | 0.931643–0.985853 | not-applicable | 0.962887 | 0.998263 (0.860722–1.002629) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/random/get-value` | 30 | 151634.500 | 3155.500 | 156794.500 | 3420.500 | 1.011911 | 0.982327–1.044093 | not-applicable | 1.005564 | 0.986753 (0.873371–0.997791) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/sequential/contains-key` | 30 | 100740.000 | 2060.000 | 98655.000 | 1205.000 | 0.977572 | 0.948588–0.994322 | not-applicable | 0.959865 | 0.997657 (0.919274–1.007627) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/sequential/get` | 30 | 97735.000 | 2590.500 | 96765.000 | 2275.000 | 0.971050 | 0.944011–0.995120 | not-applicable | 1.004388 | 0.975492 (0.870110–0.994986) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/sequential/get-value` | 30 | 98025.000 | 2740.500 | 92975.000 | 1760.000 | 0.937081 | 0.916467–0.977052 | not-applicable | 0.932399 | 0.996500 (0.877760–0.999098) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/skewed-hot/contains-key` | 30 | 83049.500 | 1865.000 | 110105.000 | 1010.000 | 1.315705 | 1.256650–1.341040 | not-applicable | 1.313075 | 0.979660 (0.849812–1.002513) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/skewed-hot/get` | 30 | 80940.000 | 3465.000 | 110300.000 | 985.000 | 1.365590 | 1.334936–1.409590 | not-applicable | 1.391228 | 1.000000 (0.831013–1.004037) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-hit/skewed-hot/get-value` | 30 | 83375.000 | 2715.000 | 112609.000 | 955.000 | 1.345442 | 1.310282–1.368245 | not-applicable | 1.339332 | 0.997094 (0.873631–1.000668) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-miss/random/contains-key` | 30 | 169134.500 | 3320.000 | 110819.500 | 2404.500 | 0.633445 | 0.627709–0.668253 | not-applicable | 0.639591 | 0.994452 (0.879875–0.998818) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/lookup-miss/random/get` | 30 | 171120.000 | 3910.500 | 109309.500 | 2520.000 | 0.624583 | 0.616755–0.651915 | not-applicable | 0.628990 | 0.992212 (0.832286–0.995121) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/remove/random` | 30 | 27859.500 | 1440.000 | 35755.000 | 4060.000 | 1.301957 | 1.169793–1.420186 | not-applicable | 1.280308 | 0.945751 (0.909765–0.995117) |
| layout | `btree/layout/map/key-32-bytes/value-4-bytes/working-set/33911/update/random` | 30 | 55160.000 | 2579.500 | 68034.500 | 5034.500 | 1.223639 | 1.136483–1.392567 | not-applicable | 1.188522 | 0.995580 (0.861365–1.005626) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/insert/random` | 30 | 20689.500 | 1260.500 | 23915.000 | 1510.000 | 1.161639 | 1.152881–1.167716 | not-applicable | 1.154288 | 0.990416 (0.885746–1.001762) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/random/contains-key` | 30 | 140179.500 | 3659.500 | 128720.000 | 1659.500 | 0.894354 | 0.876413–0.927867 | not-applicable | 0.892993 | 0.995413 (0.856900–0.997678) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/random/get` | 30 | 141325.000 | 3845.000 | 125935.000 | 2600.000 | 0.875984 | 0.861351–0.919066 | not-applicable | 0.878367 | 0.986651 (0.914460–0.997176) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/random/get-value` | 30 | 158190.000 | 6550.000 | 143369.500 | 5694.500 | 0.874568 | 0.858367–0.957254 | not-applicable | 0.876801 | 0.947423 (0.802024–0.999762) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/sequential/contains-key` | 30 | 104395.000 | 4085.000 | 90110.000 | 7134.500 | 0.836123 | 0.811316–0.911003 | not-applicable | 0.820269 | 1.012514 (1.004990–1.027516) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/sequential/get` | 30 | 103530.000 | 2369.500 | 87364.500 | 5770.000 | 0.809460 | 0.796492–0.887818 | not-applicable | 0.812047 | 1.005784 (1.001121–1.013410) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/sequential/get-value` | 30 | 110145.000 | 3695.000 | 104120.000 | 1779.500 | 0.949073 | 0.924778–0.959165 | not-applicable | 0.921466 | 1.006254 (1.004036–1.016010) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/skewed-hot/contains-key` | 30 | 66004.500 | 1594.500 | 103950.000 | 280.000 | 1.560586 | 1.473335–1.591122 | not-applicable | 1.522439 | 0.992399 (0.877456–1.000139) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/skewed-hot/get` | 30 | 67605.000 | 1895.000 | 103060.000 | 475.000 | 1.514012 | 1.458474–1.539651 | not-applicable | 1.490067 | 0.996454 (0.868069–1.006111) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-hit/skewed-hot/get-value` | 30 | 71445.000 | 2225.000 | 109594.500 | 209.500 | 1.526069 | 1.482248–1.553776 | not-applicable | 1.528835 | 0.979361 (0.844410–0.997578) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-miss/random/contains-key` | 30 | 145769.500 | 4655.000 | 91914.500 | 3430.000 | 0.615723 | 0.602994–0.667122 | not-applicable | 0.619235 | 0.990364 (0.879869–0.997001) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/lookup-miss/random/get` | 30 | 149090.000 | 4335.500 | 93944.500 | 2790.500 | 0.598365 | 0.588166–0.640135 | not-applicable | 0.604306 | 0.995814 (0.883119–1.000514) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/remove/random` | 30 | 27844.500 | 1725.000 | 34675.000 | 2710.500 | 1.234505 | 1.162284–1.316766 | not-applicable | 1.236923 | 0.986161 (0.890464–0.995747) |
| layout | `btree/layout/map/key-4-bytes/value-32-bytes/working-set/33911/update/random` | 30 | 50969.500 | 5719.500 | 63919.500 | 3304.500 | 1.217847 | 1.155958–1.482904 | not-applicable | 1.214258 | 0.989327 (0.853885–1.001060) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/insert/random` | 30 | 19980.000 | 1285.000 | 23230.000 | 1219.500 | 1.173873 | 1.167461–1.185586 | not-applicable | 1.181157 | 0.994796 (0.991097–0.998024) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/random/contains-key` | 30 | 136514.500 | 2190.500 | 123350.000 | 2105.000 | 0.897056 | 0.876443–0.918524 | not-applicable | 0.897656 | 1.006784 (0.999090–1.015801) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/random/get` | 30 | 139534.500 | 2950.000 | 122869.500 | 3144.500 | 0.863413 | 0.856344–0.893343 | not-applicable | 0.866230 | 1.003462 (0.999184–1.009557) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/random/get-value` | 30 | 138184.000 | 4180.000 | 124664.500 | 1834.500 | 0.894833 | 0.876397–0.916250 | not-applicable | 0.906058 | 1.000652 (0.996946–1.005776) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/sequential/contains-key` | 30 | 97635.000 | 2710.500 | 82959.500 | 3865.000 | 0.832572 | 0.811735–0.851185 | not-applicable | 0.823668 | 1.005992 (1.002384–1.011801) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/sequential/get` | 30 | 98499.500 | 2835.000 | 80159.500 | 2275.000 | 0.808557 | 0.784332–0.821856 | not-applicable | 0.807726 | 1.005709 (1.000006–1.009989) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/sequential/get-value` | 30 | 96729.500 | 2430.000 | 82389.500 | 2000.000 | 0.828972 | 0.811811–0.845094 | not-applicable | 0.837347 | 1.004894 (0.992990–1.010392) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/skewed-hot/contains-key` | 30 | 66265.000 | 1804.500 | 103259.000 | 295.000 | 1.553518 | 1.463763–1.577279 | not-applicable | 1.564574 | 1.002663 (1.000440–1.003885) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/skewed-hot/get` | 30 | 69095.000 | 1790.000 | 102309.500 | 295.000 | 1.483503 | 1.444476–1.493590 | not-applicable | 1.483509 | 1.001613 (0.997948–1.004513) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-hit/skewed-hot/get-value` | 30 | 68305.000 | 3070.000 | 103600.000 | 479.500 | 1.502256 | 1.409857–1.553022 | not-applicable | 1.544458 | 1.001505 (0.996576–1.006452) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-miss/random/contains-key` | 30 | 139244.500 | 2435.000 | 88259.500 | 2305.000 | 0.618761 | 0.612445–0.652019 | not-applicable | 0.625477 | 1.003286 (0.996845–1.004399) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/lookup-miss/random/get` | 30 | 142749.000 | 2330.500 | 88179.500 | 2419.500 | 0.604458 | 0.598832–0.632263 | not-applicable | 0.607547 | 1.004338 (0.998395–1.009703) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/remove/random` | 30 | 24870.000 | 1295.000 | 31265.000 | 1985.000 | 1.264937 | 1.244951–1.284454 | not-applicable | 1.256075 | 1.004098 (0.997487–1.008601) |
| layout | `btree/layout/map/key-4-bytes/value-4-bytes/working-set/33911/update/random` | 30 | 48749.500 | 839.500 | 60450.000 | 1460.500 | 1.246922 | 1.221869–1.267355 | not-applicable | 1.241744 | 0.994552 (0.989820–1.000340) |
| layout | `btree/layout/set/key-32-bytes/working-set/33911/insert/random` | 30 | 16575.000 | 825.000 | 23110.000 | 1500.000 | 1.373079 | 1.353807–1.403770 | not-applicable | 1.379286 | 0.953862 (0.872326–0.973384) |
| layout | `btree/layout/set/key-32-bytes/working-set/33911/lookup-hit/random` | 30 | 162875.000 | 3249.500 | 151519.500 | 4260.500 | 0.904160 | 0.895443–0.965182 | not-applicable | 0.915946 | 0.997481 (0.876823–1.004512) |
| layout | `btree/layout/set/key-32-bytes/working-set/33911/lookup-hit/sequential` | 30 | 107559.500 | 944.500 | 96765.000 | 2069.500 | 0.898375 | 0.883365–0.905503 | not-applicable | 0.900937 | 0.984247 (0.868752–0.993802) |
| layout | `btree/layout/set/key-32-bytes/working-set/33911/lookup-hit/skewed-hot` | 30 | 85564.000 | 1165.000 | 108915.000 | 1060.500 | 1.261932 | 1.255119–1.285972 | not-applicable | 1.273318 | 0.999907 (0.830696–1.004853) |
| layout | `btree/layout/set/key-32-bytes/working-set/33911/lookup-miss/random` | 30 | 183654.500 | 4545.000 | 111164.500 | 2340.000 | 0.591624 | 0.581201–0.610002 | not-applicable | 0.587224 | 1.008766 (0.844885–1.013523) |
| layout | `btree/layout/set/key-32-bytes/working-set/33911/remove/random` | 30 | 24760.000 | 1895.000 | 28815.000 | 6190.000 | 1.240163 | 0.979432–1.315573 | not-applicable | 1.200786 | 0.936290 (0.822238–1.016924) |
| layout | `btree/layout/set/key-32-bytes/working-set/33911/update/random` | 30 | 47284.500 | 2445.000 | 61025.000 | 4355.000 | 1.355258 | 1.167735–1.390369 | not-applicable | 1.283924 | 0.987229 (0.872467–0.993340) |
| layout | `btree/layout/set/key-4-bytes/working-set/33911/insert/random` | 30 | 18505.000 | 1575.000 | 21449.500 | 1370.000 | 1.180206 | 1.173377–1.192079 | not-applicable | 1.186381 | 0.997213 (0.990844–1.003273) |
| layout | `btree/layout/set/key-4-bytes/working-set/33911/lookup-hit/random` | 30 | 156324.500 | 2210.000 | 121025.000 | 736.000 | 0.777176 | 0.760913–0.783959 | not-applicable | 0.762113 | 1.002728 (0.909947–1.008876) |
| layout | `btree/layout/set/key-4-bytes/working-set/33911/lookup-hit/sequential` | 30 | 111954.000 | 1844.000 | 78745.000 | 1959.500 | 0.704085 | 0.688868–0.723113 | not-applicable | 0.707532 | 1.000260 (0.877286–1.003798) |
| layout | `btree/layout/set/key-4-bytes/working-set/33911/lookup-hit/skewed-hot` | 30 | 88094.500 | 3355.000 | 103234.500 | 825.000 | 1.166863 | 1.084761–1.195467 | not-applicable | 1.174778 | 0.966934 (0.821681–0.995579) |
| layout | `btree/layout/set/key-4-bytes/working-set/33911/lookup-miss/random` | 30 | 158739.500 | 2069.500 | 84620.000 | 1125.000 | 0.532374 | 0.523422–0.539459 | not-applicable | 0.530603 | 1.001113 (0.894878–1.009287) |
| layout | `btree/layout/set/key-4-bytes/working-set/33911/remove/random` | 30 | 23470.000 | 1955.000 | 17965.000 | 4185.500 | 0.858050 | 0.688575–0.920617 | not-applicable | 0.869567 | 0.996004 (0.883663–1.013384) |
| layout | `btree/layout/set/key-4-bytes/working-set/33911/update/random` | 30 | 45900.000 | 635.000 | 56995.000 | 1140.000 | 1.245849 | 1.239519–1.252710 | not-applicable | 1.245459 | 1.001322 (0.913982–1.005783) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/insert-ascending/33911` | 30 | 1086632.000 | 16425.000 | 1091497.500 | 3580.000 | 1.007214 | 0.998076–1.020676 | not-applicable | 1.010177 | 0.797499 (0.792269–0.898525) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/insert-random/33911` | 30 | 2027785.000 | 15830.000 | 2908493.500 | 6035.000 | 1.435520 | 1.420923–1.441419 | not-applicable | 1.433780 | 0.786750 (0.784607–0.893461) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/random/insert-ascending/items-33911/queries-4096` | 30 | 177954.500 | 2615.000 | 160814.000 | 3775.000 | 0.897973 | 0.877195–0.915846 | not-applicable | 0.918202 | 0.794582 (0.788307–0.902406) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/random/insert-random/items-33911/queries-4096` | 30 | 177944.500 | 2240.500 | 208739.500 | 8499.500 | 1.156660 | 1.111753–1.192082 | not-applicable | 1.157401 | 0.784398 (0.780128–0.918760) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/sequential/insert-ascending/items-33911/queries-4096` | 30 | 103644.500 | 1939.500 | 101999.500 | 3445.000 | 0.990884 | 0.960018–1.002357 | not-applicable | 0.985051 | 0.832024 (0.800883–0.957680) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/sequential/insert-random/items-33911/queries-4096` | 30 | 106074.500 | 2190.000 | 160479.000 | 3555.000 | 1.516441 | 1.472068–1.529110 | not-applicable | 1.520987 | 0.784717 (0.780456–0.893274) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/skewed-hot/insert-ascending/items-33911/queries-4096` | 30 | 89100.000 | 2550.500 | 110094.000 | 1629.500 | 1.226716 | 1.197937–1.250657 | not-applicable | 1.234470 | 0.800400 (0.786956–0.909096) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/skewed-hot/insert-random/items-33911/queries-4096` | 30 | 90125.000 | 1979.500 | 146874.500 | 2510.000 | 1.608145 | 1.598717–1.632457 | not-applicable | 1.621895 | 0.786356 (0.785485–0.898404) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-miss/ascending/items-33911/queries-4096` | 30 | 120345.000 | 1815.000 | 90265.000 | 265.500 | 0.749740 | 0.744509–0.757889 | not-applicable | 0.762132 | 0.791202 (0.788688–0.901629) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/lookup-miss/random/items-33911/queries-4096` | 30 | 119449.500 | 1209.500 | 143044.500 | 2145.500 | 1.201958 | 1.175784–1.216772 | not-applicable | 1.193211 | 0.783905 (0.779523–0.890230) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/remove-random/insert-ascending/33911` | 30 | 2018970.500 | 6469.500 | 3221716.500 | 19405.000 | 1.595565 | 1.583909–1.604129 | not-applicable | 1.589426 | 0.799091 (0.783621–0.898016) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/remove-random/insert-random/33911` | 30 | 2027520.000 | 3225.000 | 3060768.000 | 9109.500 | 1.511094 | 1.506806–1.515317 | not-applicable | 1.509634 | 1.005297 (0.784966–1.009855) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/remove-sequential/insert-ascending/33911` | 30 | 1179677.000 | 42590.000 | 1115607.000 | 16680.000 | 0.975734 | 0.936325–1.030461 | not-applicable | 1.233845 | 0.795646 (0.781773–0.848470) |
| standard | `btree/wide-key-value/key-32-bytes/value-32-bytes/remove-sequential/insert-random/33911` | 30 | 2040154.500 | 11365.000 | 3045777.500 | 12040.000 | 1.495177 | 1.488363–1.499601 | not-applicable | 1.501855 | 0.789084 (0.781750–0.876966) |
| standard | `btree/working-set/insert/ascending/33911` | 30 | 1055487.500 | 5350.500 | 845993.000 | 3200.500 | 0.801877 | 0.798913–0.804159 | not-applicable | 0.801851 | 0.787867 (0.783747–0.885066) |
| standard | `btree/working-set/insert/random/33911` | 30 | 1783486.000 | 7350.500 | 2319319.500 | 12595.000 | 1.302091 | 1.296665–1.305719 | not-applicable | 1.299458 | 0.788739 (0.785246–0.892812) |
| standard | `btree/working-set/insert/reverse/33911` | 30 | 591294.000 | 9289.500 | 624968.500 | 7430.000 | 1.064398 | 1.051277–1.077401 | not-applicable | 1.062126 | 0.826202 (0.813955–0.890160) |
| standard | `btree/working-set/lookup-hit/random/items-33911/queries-4096` | 30 | 159495.000 | 2350.500 | 124729.500 | 3135.000 | 0.780578 | 0.751490–0.801907 | not-applicable | 0.780407 | 0.786832 (0.777153–0.849427) |
| standard | `btree/working-set/lookup-hit/sequential/items-33911/queries-4096` | 30 | 114764.000 | 1034.500 | 83975.000 | 3140.000 | 0.729219 | 0.706230–0.744600 | not-applicable | 0.731173 | 0.806012 (0.795590–0.954297) |
| standard | `btree/working-set/lookup-hit/skewed-hot/items-33911/queries-4096` | 30 | 88060.000 | 2995.000 | 102994.500 | 285.000 | 1.169548 | 1.119723–1.185976 | not-applicable | 1.141082 | 0.788538 (0.785000–0.929299) |
| standard | `btree/working-set/lookup-miss/sequential/items-33911/queries-4096` | 30 | 117820.000 | 2490.000 | 79460.000 | 1365.000 | 0.670014 | 0.663590–0.683008 | not-applicable | 0.668353 | 0.783423 (0.777788–0.918893) |
| standard | `btree/working-set/remove-random/33911` | 30 | 1981665.500 | 4275.000 | 2526019.000 | 7055.000 | 1.273949 | 1.270977–1.275713 | not-applicable | 1.265266 | 0.791381 (0.788133–0.894520) |
| standard | `btree/working-set/remove-sequential/33911` | 30 | 443799.000 | 3690.000 | 634358.500 | 7925.000 | 1.420370 | 1.414107–1.434154 | not-applicable | 1.425641 | 0.798912 (0.781704–0.812579) |

复现：`python3 scripts/bench-tree.py --tree btree --baseline-commit d5e63628c1984741ece71b37b71b83ce06b39478 --working-set small --part all --seed 0x4a6f792120261209`。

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
