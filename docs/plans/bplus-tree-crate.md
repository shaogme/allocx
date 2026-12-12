# 独立 B+ 树 crate 实施方案

- **目标：** 维护独立的 `allocx-bplus` crate，提供 allocator-aware 的 `BPlusTreeMap` 与 `BPlusTreeSet`。
- **当前状态：** crate、主要 API 和功能实现已落地；正式的大工作集性能验收尚未完成，因此 facade 的 `bplus` feature 默认关闭，经典 `allocx-btree` 仍是现有入口。
- **规范来源：** API、失败保证、所有权和兼容要求以 [RFC 0003 §6.5](../rfcs/RFC-0003-collections.md) 为准。本文件只保留实现概览和后续验证约束。

## 1. 实施方案

### Crate 与依赖

`allocx-bplus` 是独立的 `no_std` crate，只依赖 `allocx-core` 的分配与释放契约。生产代码不依赖 Rust `alloc`、`std`、全局 allocator、具体 allocator backend 或经典 B-tree crate。集合由调用方显式传入并按值持有 allocator handle。Facade feature 保持 opt-in；只有完成 RFC 规定的性能、安全和空间验收后，才可另行评估迁移现有 `btree` 入口。

### 节点与路由

生产布局采用每叶最多 64 个条目的连续 key 区、独立 payload 区和 key-index-to-payload-slot 目录，以及最多 63 个 child 的内部节点。叶内 key 按排序顺序连续存放，lower-bound 直接比较 key 区；payload 目录只用于访问 Map value，Set 仍复用 `V = ()` 的 Map 实现。叶链用于有序遍历。内部节点拥有 child，separator 以非拥有 `BoundaryRef` 直接引用右侧子树最左叶的 key 区首地址，不复制用户 key。key 区基址在叶生命周期内固定，因此首 key 更新不会使活 separator 指向失效地址；释放叶前仍须先从 owning tree 和父节点摘除引用。内部节点按 separator 的 upper-bound 规则路由，到达叶后再用 lower-bound 查找实际条目。

节点按精确布局向传入的 `Release` allocator 单独申请和归还。搜索、迭代、范围遍历及析构使用由树高上界约束的固定状态，不依赖临时堆分配。`BPlusTreeSet` 复用 Map 的节点和算法。

### 修改与资源失败

插入按 plan → reserve → commit 执行：先完成比较和路径规划，再一次性预留所需节点，最后在不再分配或调用用户代码的阶段提交。任何预留失败都释放本次暂存节点、返还输入，并保持树内容、根、长度和叶链不变。删除不分配，通过借位、合并和根收缩恢复占用约束。

范围与迭代沿叶链推进，双端游标须防止重复产出。克隆目标树时重建目标自己的 separator 引用，不能复制源树的裸指针。析构只沿 owning child graph 释放节点；面对用户析构 panic，必须避免重复析构、双重释放和未定义行为。

### 后续维护顺序

1. 保持 RFC 中的节点占用、边界引用、叶链和所有权不变量，并用结构检查器覆盖随机操作。
2. 修改搜索、插入或删除时，先补齐分裂、回滚、析构和 panic 边界回归，再做性能比较。
3. 先用独立 profile 定位实际成本；候选计时关闭 diagnostics，B+ 与经典 B-tree 分别和标准库成对比较，使用相同输入及 allocator 条件，不互相比较。
4. 只有逐项性能门槛、安全验收及空间成本说明全部满足，才考虑改变默认入口；否则 B+ crate 继续 opt-in。

## 2. 验证要求

正确性验证覆盖 Map/Set 与标准库差分、所有插入分裂位置、删除借位/合并/根收缩、separator 与叶链一致性、allocator 失败原子性、克隆失败、ZST 和超对齐类型、比较与析构 panic、非 Copy 值恰好析构一次，以及双端和可变迭代的别名边界。unsafe 路径需通过 Miri、no-alloc 链接检查和独立审查。

性能验收沿用 RFC 的逐 workload 规则：使用 diagnostics 关闭的正式构建，B+ 与经典 B-tree 各自只对照 std，分别报告性能与空间成本；`B+ / std` 的 95% 配对区间上界须不高于 1.05。正式数据集须大于目标机器 LLC。缓存内候选筛选不能替代正式验收，也不能用整体均值掩盖单项回退。

## 3. 已验证不应重试的方案

下列候选已在当前实现和基准条件下验证无效或整体更慢。后续实现不得再次照搬；只有目标平台、数据布局或已测瓶颈发生实质变化，并提出新的可验证假设时，才考虑重新评估。

| 已验证候选 | 结论 | 后续约束 |
| --- | --- | --- |
| 叶容量 16 或 32 | 比默认 64 项 AoS 叶更慢。 | 保持 64 项叶；不要仅因节点更小而恢复 16/32 容量。 |
| 旧的槽位间接 SoA 叶布局 | 比当时的 64 项 AoS 叶更慢；旧搜索也通过 `order[index]` 间接读取 key。 | 这项测量不覆盖本计划中的连续 key 区；当前布局不保留 AoS/SoA 切换 cfg，新的性能结论须来自同源码 A/B。 |
| 批量拷贝叶条目 | 已测批量拷贝方案整体慢于默认 64 项 AoS 叶。 | 不再以“批量处理应更快”为理由扩展此方案。 |
| 树私有页池 | 小数据量和大数据量下都没有明显变化。 | 继续直接向 allocator 申请节点；除非 profile 证明分配调用已成为主要成本，否则不实现或重试页池。 |
| 短节点尾部线性扫描 | 在昂贵 Ord 比较场景中表现回退。 | 保持二分搜索，不恢复固定长度的线性尾扫。 |
| 内部边缘路由与点查找专用路由 | 2026-12-06 变体的缓存内未命中 B+ 耗时增加 16–22%。2026-12-07 宽键 Map 命中首轮比值由 1.352/1.253 降至 1.198/1.101，后续同参数复跑回到 1.347/1.243，仍未过 1.05 gate；因此该候选没有稳定的通用加速证据。 | 保留宽键/窄键、命中/未命中的分层 workload；按逐项结果评估，不从单轮结果推断通用加速。 |
| 删除路径记录与叶间搬移 | 2026-12-07 对当前未暂存版本和暂存快照各做三轮交错复测。按 B+ 绝对耗时比较，64 项 Map/Set 随机删除中位数分别降低约 15.6%/12.6%；8192 项 Map/Set 随机删除降低约 2.1%；昂贵 `Ord` 随机删除降低约 22%。没有 B+ 绝对耗时回退的 95% 区间下界超过 5%。两个宽键未命中查询中位数增加约 3.8%/4.6%，区间仍跨过 5% 门槛。 | 当前路径记录和直接叶槽搬移暂未显示明确的绝对耗时回退；保留宽键未命中查询为观察项。B+ crate 仍须通过全 workload、超 LLC 与空间成本验收后才可改变默认入口。 |

既有基准结果对应连续 key 布局之前的源码状态，不能作为本次布局的性能证据。比较新旧实现时，基准 workload 和 runner 必须在两侧保持相同；不在计时调用路径上的源码改动也可能改变链接布局和函数对齐，因此异常差异仍需结合配对样本与隔离复测判断。

## 4. 尚未解决的边界

大 payload 的满叶分裂在小线程栈下曾触发栈溢出；改用批量叶搬移没有解决该问题。现有测试只覆盖已经验证通过的 payload 范围，不能据此声称任意大 payload 都满足相同栈预算。若继续处理，先单独测量和控制栈占用，再验证失败原子性与所有权。

正式的大工作集性能验收仍待完成。完成前不得宣称 B+ 已通过性能 gate，也不得迁移经典 B-tree 的默认 facade 入口。

## 5. B+ 性能运行记录

本次记录日期：2026-12-12。树 `bplus`，模式 `small`，group `all`，LLC 33,554,432 bytes，seed `0x4a6f792120261209`，CPU affinity `0`。运行方式：six interleaved baseline/candidate rounds。CPU `AMD Ryzen 9 7950X 16-Core Processor`；Rust `1.100.1`；Cargo `cargo 1.100.1 (3acc79c0c 2026-11-05)`；target `x86_64-unknown-linux-gnu`；kernel `Linux 7.3.6-xanmod1`；allocator `System; allocx reports Release default helper and prefix-only System.realloc override with helper fallback for other ranges; std same-capability growth uses GlobalAlloc allocate/copy/deallocate; std native reference uses System.realloc`；optimization `profile=bench;opt-level=3 (Cargo default);debug-assertions=false (Cargo default);codegen-units=default;lto=false (Cargo default);RUSTFLAGS=unset`。所选 allocx tree workload 与标准库逐项配对；正式 timing diagnostics 为 `disabled`。

本次记录 `not-applicable`。small 工作集的 gate 固定为 `not-applicable`。full 工作集的性能条件为 `not-applicable`；整体验收为 `not-applicable`，因为空间成本与独立安全验收不由本 driver 判定。单组运行与 small 运行不产生 gate 结论。

Candidate source fingerprint `cc58d2a164ea81ebc584a74f2e9c5bef5fa1e785f375f5b8d1d14b6d9d6d0488`；baseline source fingerprint `4b821f4b379147a3bf30269443b43b4eca611bfa1246b528e7ecd41b9b264ad3`；benchmark fingerprint `d2fe0260d6f838b56d120ecc135c2bd01d6c0b175f0b84077757ced792f052a8`；measurement fingerprint `bb95ea10d1fe335b2e93a7870dcf6851cf4e4d8a4e8e7948bc2d7e2154c08639`。基线提交：`4180fc25da6335509f88753b672670d7f1de8636`。原始日志、预检 profile、冻结 workload plan 和 JSON 摘要保存在 `/tmp/allocx-tree-20261212T171711Z`。

### 工作集 profile

| Family | Items | std tree bytes | B+ tree requested bytes | Input buffer estimate | Tree bytes / LLC (std, allocx) |
| --- | ---: | ---: | ---: | ---: | ---: |
| costly-ord-map | 34,507 | 1,305,960 | 2,622,016 | 3,174,644 | 0.039×, 0.078× |
| layout-map-k32-v32 | 34,507 | 2,285,328 | 4,553,792 | 9,938,016 | 0.068×, 0.136× |
| layout-map-k32-v4 | 34,507 | 1,305,960 | 2,622,016 | 2,263,780 | 0.039×, 0.078× |
| layout-map-k4-v32 | 34,507 | 1,305,960 | 2,622,016 | 1,805,028 | 0.039×, 0.078× |
| layout-map-k4-v4 | 34,507 | 351,704 | 690,240 | 781,488 | 0.010×, 0.021× |
| layout-set-k32 | 34,507 | 1,180,400 | 2,346,048 | 2,117,560 | 0.035×, 0.070× |
| layout-set-k4 | 34,507 | 201,032 | 414,272 | 635,268 | 0.006×, 0.012× |
| standard-map | 34,507 | 351,704 | 690,240 | 690,140 | 0.010×, 0.021× |
| standard-set | 34,507 | 201,032 | 414,272 | 690,140 | 0.006×, 0.012× |

### 逐 workload 计时结果

| Group | Workload | Samples | std median (ns) | std MAD (ns) | B+ tree median (ns) | allocx MAD (ns) | allocx / std | 95% paired interval | Performance condition | Baseline allocx / std | Candidate / baseline interval |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- | ---: | ---: |
| standard | `bplus-api/map/clear/34507` | 30 | 234384.000 | 1279.500 | 9865.000 | 120.000 | 0.041794 | 0.041475–0.042254 | not-applicable | 0.042515 | 0.988446 (0.981139–0.993114) |
| standard | `bplus-api/map/clone/34507` | 30 | 55491.000 | 470.000 | 39280.500 | 460.000 | 0.704440 | 0.700979–0.711404 | not-applicable | 0.703442 | 0.997736 (0.990366–1.005853) |
| standard | `bplus-api/map/get-mut/34507` | 30 | 699799.500 | 5145.500 | 487552.000 | 5310.000 | 0.694110 | 0.688115–0.699958 | not-applicable | 0.690159 | 1.007770 (1.001402–1.013807) |
| standard | `bplus-api/map/iterate-interleaved-ends/34507` | 30 | 37455.500 | 60.000 | 24600.500 | 60.000 | 0.654957 | 0.654484–0.657193 | not-applicable | 0.655729 | 0.999188 (0.995521–1.000592) |
| standard | `bplus-api/map/iterate-nth-back/34507` | 30 | 18234.062 | 83.062 | 1216.875 | 8.125 | 0.066652 | 0.066217–0.066999 | not-applicable | 0.067415 | 0.984748 (0.960214–0.996934) |
| standard | `bplus-api/map/iterate-nth/34507` | 30 | 15490.450 | 72.250 | 2016.500 | 27.000 | 0.129810 | 0.128096–0.130767 | not-applicable | 0.128408 | 1.006546 (0.999500–1.017650) |
| standard | `bplus-api/map/iterate/34507` | 30 | 20725.000 | 70.000 | 18770.000 | 109.000 | 0.902747 | 0.900862–0.909488 | not-applicable | 0.905689 | 0.999994 (0.992328–1.006355) |
| standard | `bplus-api/map/pop-first/34507` | 30 | 510537.500 | 4119.500 | 273479.000 | 7465.000 | 0.531419 | 0.523577–0.542859 | not-applicable | 0.534852 | 1.001677 (0.830753–1.026111) |
| standard | `bplus-api/map/pop-last/34507` | 30 | 531387.000 | 2595.500 | 137802.000 | 1125.500 | 0.259178 | 0.256675–0.259906 | not-applicable | 0.257217 | 1.000829 (0.995169–1.006632) |
| standard | `bplus-api/map/range-hit/34507` | 30 | 13102.750 | 45.000 | 8252.750 | 62.750 | 0.628363 | 0.623178–0.632911 | not-applicable | 0.620561 | 1.015051 (0.998514–1.020058) |
| standard | `bplus-api/map/range-miss/34507` | 30 | 35.500 | 6.154 | 28.770 | 0.556 | 0.810079 | 0.750121–0.892987 | not-applicable | 0.821159 | 0.981094 (0.958914–0.999693) |
| standard | `bplus-api/map/range-nth-back/34507` | 30 | 6966.945 | 34.497 | 698.885 | 9.968 | 0.099557 | 0.098088–0.101816 | not-applicable | 0.099549 | 1.000322 (0.942335–1.016811) |
| standard | `bplus-api/map/range-nth/34507` | 30 | 8197.050 | 60.187 | 849.500 | 23.000 | 0.104252 | 0.102826–0.105074 | not-applicable | 0.101769 | 1.042611 (0.979951–1.068103) |
| standard | `bplus-api/set/iterate-interleaved-ends/34507` | 30 | 28345.000 | 184.000 | 21510.000 | 94.500 | 0.759500 | 0.757859–0.760889 | not-applicable | 0.759735 | 1.003246 (0.998812–1.007955) |
| standard | `bplus-api/set/iterate-nth-back/34507` | 30 | 17996.944 | 345.806 | 1126.667 | 16.111 | 0.063001 | 0.062202–0.072469 | not-applicable | 0.063496 | 0.981339 (0.975752–0.988827) |
| standard | `bplus-api/set/iterate-nth/34507` | 30 | 15288.965 | 107.215 | 1668.417 | 67.703 | 0.107773 | 0.104403–0.111281 | not-applicable | 0.099038 | 1.097753 (1.076251–1.111039) |
| standard | `bplus-api/set/iterate/34507` | 30 | 24690.000 | 104.500 | 18685.000 | 160.500 | 0.756107 | 0.749839–0.758829 | not-applicable | 0.759461 | 0.998429 (0.986723–1.007507) |
| standard | `bplus-api/set/pop-first/34507` | 30 | 406780.000 | 5680.000 | 261213.500 | 6175.000 | 0.645883 | 0.634342–0.655640 | not-applicable | 0.648681 | 0.982363 (0.942339–1.020264) |
| standard | `bplus-api/set/pop-last/34507` | 30 | 403010.500 | 2715.500 | 140347.000 | 760.000 | 0.349184 | 0.347220–0.350813 | not-applicable | 0.348700 | 0.999323 (0.992159–1.004672) |
| standard | `bplus-api/set/range-hit/34507` | 30 | 9932.750 | 57.500 | 6505.000 | 25.000 | 0.655530 | 0.654198–0.656328 | not-applicable | 0.653557 | 0.998885 (0.995854–1.001465) |
| standard | `bplus-api/set/range-miss/34507` | 30 | 33.125 | 1.250 | 28.840 | 0.715 | 0.872710 | 0.849205–0.931834 | not-applicable | 0.931895 | 1.022163 (1.011581–1.037267) |
| standard | `bplus-api/set/range-nth-back/34507` | 30 | 7144.800 | 48.100 | 614.000 | 3.000 | 0.085940 | 0.085370–0.086282 | not-applicable | 0.091258 | 0.948151 (0.937825–0.955092) |
| standard | `bplus-api/set/range-nth/34507` | 30 | 7459.727 | 59.996 | 716.452 | 12.445 | 0.095631 | 0.094907–0.096923 | not-applicable | 0.096097 | 1.022986 (1.000866–1.035214) |
| standard | `bplus-set/working-set/insert/ascending/34507` | 30 | 1056839.500 | 25715.000 | 549042.500 | 2125.000 | 0.531269 | 0.516721–0.540396 | not-applicable | 0.529996 | 0.995394 (0.991694–1.000592) |
| standard | `bplus-set/working-set/insert/random/34507` | 30 | 1700254.000 | 6620.500 | 1957237.000 | 6844.000 | 1.153558 | 1.147987–1.156767 | not-applicable | 1.152808 | 0.996908 (0.994472–1.002306) |
| standard | `bplus-set/working-set/insert/reverse/34507` | 30 | 592143.500 | 4845.500 | 451426.000 | 6375.500 | 0.756373 | 0.750985–0.769609 | not-applicable | 0.772086 | 0.997281 (0.987912–1.015897) |
| standard | `bplus-set/working-set/lookup-hit/random/items-34507/queries-4096` | 30 | 158922.500 | 1140.000 | 200163.000 | 8985.000 | 1.208547 | 1.188919–1.297689 | not-applicable | 1.223344 | 0.999972 (0.996911–1.004108) |
| standard | `bplus-set/working-set/lookup-hit/sequential/items-34507/queries-4096` | 30 | 115706.000 | 704.500 | 89206.000 | 2075.500 | 0.775723 | 0.762422–0.785463 | not-applicable | 0.776784 | 0.997193 (0.993715–1.002564) |
| standard | `bplus-set/working-set/lookup-hit/skewed-hot/items-34507/queries-4096` | 30 | 92446.500 | 2050.500 | 80996.000 | 6780.000 | 0.854836 | 0.785538–0.923722 | not-applicable | 0.853318 | 1.001927 (0.995782–1.007791) |
| standard | `bplus-set/working-set/lookup-miss/sequential/items-34507/queries-4096` | 30 | 117132.000 | 945.500 | 64591.000 | 845.000 | 0.556452 | 0.545028–0.565886 | not-applicable | 0.560129 | 0.995227 (0.978633–1.002012) |
| standard | `bplus-set/working-set/remove-random/34507` | 30 | 1648863.000 | 14836.000 | 2002388.500 | 14646.000 | 1.212907 | 1.206846–1.222398 | not-applicable | 1.217137 | 1.002661 (0.998846–1.007848) |
| standard | `bplus-set/working-set/remove-sequential/34507` | 30 | 426891.000 | 2760.000 | 389841.000 | 8420.500 | 0.915081 | 0.905161–0.956727 | not-applicable | 0.913304 | 1.017405 (0.997333–1.044857) |
| standard | `bplus/costly-ord/key-4-bytes/value-32-bytes/insert-ascending/34507` | 30 | 6628969.000 | 13545.500 | 2883485.500 | 7185.000 | 0.435138 | 0.433838–0.435634 | not-applicable | 0.434842 | 1.002564 (0.999157–1.003740) |
| standard | `bplus/costly-ord/key-4-bytes/value-32-bytes/insert-random/34507` | 30 | 4990329.500 | 17910.000 | 3557390.000 | 9675.500 | 0.712928 | 0.709347–0.715593 | not-applicable | 0.715392 | 1.001687 (0.998245–1.004056) |
| standard | `bplus/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/random/insert-ascending/items-34507/queries-4096` | 30 | 567278.000 | 4245.000 | 419881.000 | 4955.000 | 0.731552 | 0.728926–0.745988 | not-applicable | 0.732505 | 1.000439 (0.998873–1.001307) |
| standard | `bplus/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/random/insert-random/items-34507/queries-4096` | 30 | 569012.500 | 3795.000 | 408640.500 | 5120.000 | 0.713079 | 0.707466–0.726636 | not-applicable | 0.716466 | 0.998040 (0.995105–1.000330) |
| standard | `bplus/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/sequential/insert-ascending/items-34507/queries-4096` | 30 | 529047.500 | 3525.000 | 357410.000 | 2950.000 | 0.672678 | 0.670707–0.679788 | not-applicable | 0.669952 | 1.000679 (0.999774–1.001159) |
| standard | `bplus/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/sequential/insert-random/items-34507/queries-4096` | 30 | 528772.500 | 3190.000 | 347140.000 | 3940.000 | 0.650083 | 0.647853–0.658585 | not-applicable | 0.655472 | 0.998309 (0.995496–0.999684) |
| standard | `bplus/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/skewed-hot/insert-ascending/items-34507/queries-4096` | 30 | 343730.000 | 2070.000 | 386751.000 | 3030.000 | 1.121090 | 1.111107–1.124551 | not-applicable | 1.122315 | 0.999778 (0.998281–1.000274) |
| standard | `bplus/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/skewed-hot/insert-random/items-34507/queries-4096` | 30 | 346000.000 | 2815.000 | 350889.500 | 2074.500 | 1.012982 | 1.007049–1.017994 | not-applicable | 1.018795 | 0.999672 (0.998794–0.999885) |
| standard | `bplus/costly-ord/key-4-bytes/value-32-bytes/lookup-miss/ascending/items-34507/queries-4096` | 30 | 551823.000 | 3340.500 | 369085.500 | 3345.000 | 0.663704 | 0.661410–0.671198 | not-applicable | 0.665792 | 1.000069 (0.998884–1.000640) |
| standard | `bplus/costly-ord/key-4-bytes/value-32-bytes/lookup-miss/random/items-34507/queries-4096` | 30 | 550132.500 | 3405.000 | 361530.000 | 3120.000 | 0.652560 | 0.650107–0.661566 | not-applicable | 0.651775 | 1.000656 (0.999594–1.001973) |
| standard | `bplus/costly-ord/key-4-bytes/value-32-bytes/remove-random/insert-ascending/34507` | 30 | 4999625.500 | 15040.500 | 3685721.500 | 12589.500 | 0.738248 | 0.735054–0.740138 | not-applicable | 0.734570 | 1.005890 (1.004558–1.008617) |
| standard | `bplus/costly-ord/key-4-bytes/value-32-bytes/remove-random/insert-random/34507` | 30 | 4986556.000 | 9689.500 | 3620261.000 | 7900.500 | 0.726403 | 0.725279–0.727872 | not-applicable | 0.723958 | 1.004801 (1.003448–1.006596) |
| standard | `bplus/costly-ord/key-4-bytes/value-32-bytes/remove-sequential/insert-ascending/34507` | 30 | 1629953.000 | 12620.000 | 1524031.500 | 5340.000 | 0.937099 | 0.930736–0.943668 | not-applicable | 0.930205 | 1.004990 (1.000953–1.008719) |
| standard | `bplus/costly-ord/key-4-bytes/value-32-bytes/remove-sequential/insert-random/34507` | 30 | 4997735.000 | 10180.000 | 3629071.000 | 8349.500 | 0.725837 | 0.723864–0.727584 | not-applicable | 0.723936 | 1.004536 (1.002079–1.006619) |
| layout | `bplus/layout/map/key-32-bytes/value-32-bytes/working-set/34507/insert/random` | 30 | 21865.000 | 1150.000 | 20530.000 | 1405.500 | 0.934258 | 0.911633–0.952470 | not-applicable | 0.883182 | 1.043485 (1.015554–1.055533) |
| layout | `bplus/layout/map/key-32-bytes/value-32-bytes/working-set/34507/lookup-hit/random/contains-key` | 30 | 173682.500 | 2210.000 | 227158.000 | 10850.000 | 1.292896 | 1.235586–1.364538 | not-applicable | 1.288976 | 1.004603 (0.996937–1.009241) |
| layout | `bplus/layout/map/key-32-bytes/value-32-bytes/working-set/34507/lookup-hit/random/get` | 30 | 180427.000 | 3434.500 | 236378.000 | 10499.500 | 1.295616 | 1.227285–1.341329 | not-applicable | 1.307788 | 1.017774 (1.011954–1.024194) |
| layout | `bplus/layout/map/key-32-bytes/value-32-bytes/working-set/34507/lookup-hit/random/get-value` | 30 | 185923.000 | 3225.000 | 246888.000 | 11484.000 | 1.340505 | 1.252691–1.372443 | not-applicable | 1.300164 | 1.014805 (1.010812–1.024313) |
| layout | `bplus/layout/map/key-32-bytes/value-32-bytes/working-set/34507/lookup-hit/sequential/contains-key` | 30 | 106836.500 | 2079.500 | 111846.500 | 3135.500 | 1.052995 | 1.011705–1.066640 | not-applicable | 1.013229 | 1.011231 (1.000950–1.025277) |
| layout | `bplus/layout/map/key-32-bytes/value-32-bytes/working-set/34507/lookup-hit/sequential/get` | 30 | 114191.000 | 815.500 | 111831.000 | 2370.000 | 0.977327 | 0.966857–0.998599 | not-applicable | 0.966038 | 1.017120 (1.006545–1.042428) |
| layout | `bplus/layout/map/key-32-bytes/value-32-bytes/working-set/34507/lookup-hit/sequential/get-value` | 30 | 115557.000 | 880.500 | 120182.000 | 2400.000 | 1.036229 | 1.025365–1.051499 | not-applicable | 1.048025 | 0.994349 (0.990782–1.013745) |
| layout | `bplus/layout/map/key-32-bytes/value-32-bytes/working-set/34507/lookup-hit/skewed-hot/contains-key` | 30 | 86806.500 | 3155.000 | 104236.000 | 5689.500 | 1.220837 | 1.171909–1.267632 | not-applicable | 1.213598 | 1.018974 (1.011176–1.028433) |
| layout | `bplus/layout/map/key-32-bytes/value-32-bytes/working-set/34507/lookup-hit/skewed-hot/get` | 30 | 88206.000 | 2405.500 | 105686.500 | 4449.500 | 1.157435 | 1.138469–1.232785 | not-applicable | 1.175864 | 1.006237 (1.000298–1.010573) |
| layout | `bplus/layout/map/key-32-bytes/value-32-bytes/working-set/34507/lookup-hit/skewed-hot/get-value` | 30 | 91071.000 | 2704.500 | 110726.500 | 6685.500 | 1.153782 | 1.118901–1.259318 | not-applicable | 1.122085 | 1.014430 (1.005086–1.023215) |
| layout | `bplus/layout/map/key-32-bytes/value-32-bytes/working-set/34507/lookup-miss/random/contains-key` | 30 | 187597.500 | 3015.000 | 192493.000 | 9435.000 | 1.016927 | 0.959627–1.078921 | not-applicable | 0.998924 | 0.997704 (0.990130–1.003271) |
| layout | `bplus/layout/map/key-32-bytes/value-32-bytes/working-set/34507/lookup-miss/random/get` | 30 | 194302.500 | 3150.000 | 191532.500 | 9680.000 | 0.978403 | 0.925178–1.034935 | not-applicable | 0.957810 | 0.997780 (0.995611–1.002919) |
| layout | `bplus/layout/map/key-32-bytes/value-32-bytes/working-set/34507/remove/random` | 30 | 31825.500 | 2580.000 | 28205.000 | 6960.000 | 0.932412 | 0.666192–1.055838 | not-applicable | 0.932445 | 1.019772 (1.005838–1.027741) |
| layout | `bplus/layout/map/key-32-bytes/value-32-bytes/working-set/34507/update/random` | 30 | 55250.500 | 3354.500 | 62910.000 | 3860.500 | 1.098691 | 1.048394–1.260467 | not-applicable | 1.151151 | 1.013271 (1.005419–1.018610) |
| layout | `bplus/layout/map/key-32-bytes/value-4-bytes/working-set/34507/insert/random` | 30 | 20265.000 | 1105.000 | 18995.500 | 1170.500 | 0.951061 | 0.924007–0.970061 | not-applicable | 0.950527 | 0.992065 (0.980621–1.003045) |
| layout | `bplus/layout/map/key-32-bytes/value-4-bytes/working-set/34507/lookup-hit/random/contains-key` | 30 | 161592.000 | 2635.000 | 229053.500 | 12155.500 | 1.400540 | 1.313741–1.477418 | not-applicable | 1.387410 | 1.009163 (0.997137–1.020818) |
| layout | `bplus/layout/map/key-32-bytes/value-4-bytes/working-set/34507/lookup-hit/random/get` | 30 | 169352.000 | 4840.500 | 235918.500 | 10370.000 | 1.399293 | 1.286057–1.428688 | not-applicable | 1.374041 | 1.006129 (0.996556–1.010784) |
| layout | `bplus/layout/map/key-32-bytes/value-4-bytes/working-set/34507/lookup-hit/random/get-value` | 30 | 162432.500 | 4034.500 | 233133.000 | 11215.000 | 1.378257 | 1.364884–1.510296 | not-applicable | 1.439682 | 1.012558 (1.002052–1.018046) |
| layout | `bplus/layout/map/key-32-bytes/value-4-bytes/working-set/34507/lookup-hit/sequential/contains-key` | 30 | 99731.500 | 2055.500 | 112611.500 | 1975.500 | 1.103527 | 1.085469–1.138350 | not-applicable | 1.098521 | 1.013194 (0.997921–1.032175) |
| layout | `bplus/layout/map/key-32-bytes/value-4-bytes/working-set/34507/lookup-hit/sequential/get` | 30 | 104482.000 | 2886.000 | 113366.500 | 3865.500 | 1.080805 | 1.057247–1.112176 | not-applicable | 1.027592 | 1.006933 (0.975644–1.044965) |
| layout | `bplus/layout/map/key-32-bytes/value-4-bytes/working-set/34507/lookup-hit/sequential/get-value` | 30 | 98221.500 | 1590.000 | 114286.500 | 2194.500 | 1.142871 | 1.117483–1.180249 | not-applicable | 1.159524 | 1.012203 (0.957320–1.031440) |
| layout | `bplus/layout/map/key-32-bytes/value-4-bytes/working-set/34507/lookup-hit/skewed-hot/contains-key` | 30 | 81211.000 | 2550.000 | 101047.000 | 5711.000 | 1.205728 | 1.170441–1.261915 | not-applicable | 1.210787 | 0.992494 (0.988645–1.008682) |
| layout | `bplus/layout/map/key-32-bytes/value-4-bytes/working-set/34507/lookup-hit/skewed-hot/get` | 30 | 83791.500 | 1385.000 | 103516.500 | 6335.000 | 1.193938 | 1.152117–1.269245 | not-applicable | 1.172077 | 1.006340 (0.994580–1.013814) |
| layout | `bplus/layout/map/key-32-bytes/value-4-bytes/working-set/34507/lookup-hit/skewed-hot/get-value` | 30 | 80816.000 | 2680.000 | 102666.000 | 4890.000 | 1.237310 | 1.181980–1.314161 | not-applicable | 1.269274 | 0.988378 (0.978985–1.002478) |
| layout | `bplus/layout/map/key-32-bytes/value-4-bytes/working-set/34507/lookup-miss/random/contains-key` | 30 | 174902.000 | 2925.000 | 197323.000 | 8795.500 | 1.090719 | 1.041236–1.143818 | not-applicable | 1.051195 | 1.009087 (1.004698–1.029659) |
| layout | `bplus/layout/map/key-32-bytes/value-4-bytes/working-set/34507/lookup-miss/random/get` | 30 | 182328.000 | 3450.000 | 189793.000 | 10845.500 | 1.019288 | 0.961249–1.101573 | not-applicable | 1.007106 | 1.001234 (0.998065–1.007814) |
| layout | `bplus/layout/map/key-32-bytes/value-4-bytes/working-set/34507/remove/random` | 30 | 27605.500 | 2380.000 | 32916.000 | 4665.500 | 1.250295 | 1.033186–1.346326 | not-applicable | 1.201713 | 1.013914 (1.008723–1.033633) |
| layout | `bplus/layout/map/key-32-bytes/value-4-bytes/working-set/34507/update/random` | 30 | 55810.500 | 2720.000 | 63091.000 | 3515.500 | 1.130928 | 1.060831–1.240351 | not-applicable | 1.139288 | 1.007219 (1.003954–1.010544) |
| layout | `bplus/layout/map/key-4-bytes/value-32-bytes/working-set/34507/insert/random` | 30 | 21525.000 | 1535.000 | 18480.000 | 1715.500 | 0.836063 | 0.813860–0.905111 | not-applicable | 0.802918 | 1.025627 (1.006942–1.061699) |
| layout | `bplus/layout/map/key-4-bytes/value-32-bytes/working-set/34507/lookup-hit/random/contains-key` | 30 | 164398.000 | 4114.000 | 199368.000 | 11605.000 | 1.202474 | 1.127430–1.250387 | not-applicable | 1.196422 | 1.006576 (1.003184–1.016148) |
| layout | `bplus/layout/map/key-4-bytes/value-32-bytes/working-set/34507/lookup-hit/random/get` | 30 | 161932.000 | 5760.000 | 202318.000 | 9720.000 | 1.255242 | 1.157610–1.309683 | not-applicable | 1.235872 | 1.011503 (1.005399–1.014520) |
| layout | `bplus/layout/map/key-4-bytes/value-32-bytes/working-set/34507/lookup-hit/random/get-value` | 30 | 176517.500 | 4700.000 | 207478.000 | 9510.000 | 1.191836 | 1.102581–1.258757 | not-applicable | 1.149759 | 1.003291 (0.996784–1.014499) |
| layout | `bplus/layout/map/key-4-bytes/value-32-bytes/working-set/34507/lookup-hit/sequential/contains-key` | 30 | 116727.000 | 4310.500 | 88006.500 | 2615.000 | 0.723775 | 0.711678–0.765996 | not-applicable | 0.720059 | 1.013591 (1.005101–1.020423) |
| layout | `bplus/layout/map/key-4-bytes/value-32-bytes/working-set/34507/lookup-hit/sequential/get` | 30 | 116701.500 | 3570.000 | 87861.000 | 3535.500 | 0.758590 | 0.712222–0.782019 | not-applicable | 0.749244 | 1.001315 (0.994519–1.014491) |
| layout | `bplus/layout/map/key-4-bytes/value-32-bytes/working-set/34507/lookup-hit/sequential/get-value` | 30 | 118281.500 | 2535.000 | 94877.000 | 3075.000 | 0.794439 | 0.760387–0.815389 | not-applicable | 0.780566 | 1.001950 (0.996219–1.007647) |
| layout | `bplus/layout/map/key-4-bytes/value-32-bytes/working-set/34507/lookup-hit/skewed-hot/contains-key` | 30 | 78141.000 | 3520.000 | 74336.000 | 6500.500 | 0.925897 | 0.848047–1.030344 | not-applicable | 0.987553 | 1.000773 (0.974512–1.006838) |
| layout | `bplus/layout/map/key-4-bytes/value-32-bytes/working-set/34507/lookup-hit/skewed-hot/get` | 30 | 77261.000 | 3470.000 | 77401.000 | 5980.000 | 0.960265 | 0.905002–1.076060 | not-applicable | 0.918454 | 1.007192 (0.998783–1.015831) |
| layout | `bplus/layout/map/key-4-bytes/value-32-bytes/working-set/34507/lookup-hit/skewed-hot/get-value` | 30 | 81446.000 | 4195.000 | 82336.000 | 5275.000 | 0.958727 | 0.908473–1.055471 | not-applicable | 0.944173 | 1.021428 (1.015730–1.027817) |
| layout | `bplus/layout/map/key-4-bytes/value-32-bytes/working-set/34507/lookup-miss/random/contains-key` | 30 | 165447.000 | 3880.500 | 178897.000 | 9225.000 | 1.040370 | 1.022290–1.138345 | not-applicable | 1.083081 | 1.001476 (0.998845–1.005636) |
| layout | `bplus/layout/map/key-4-bytes/value-32-bytes/working-set/34507/lookup-miss/random/get` | 30 | 161537.500 | 4885.500 | 183082.500 | 8545.500 | 1.093605 | 1.042298–1.175509 | not-applicable | 1.137290 | 1.005853 (1.000595–1.011829) |
| layout | `bplus/layout/map/key-4-bytes/value-32-bytes/working-set/34507/remove/random` | 30 | 27720.500 | 2194.500 | 28645.500 | 3200.000 | 1.043016 | 0.966364–1.062345 | not-applicable | 1.023428 | 1.008547 (1.003261–1.014645) |
| layout | `bplus/layout/map/key-4-bytes/value-32-bytes/working-set/34507/update/random` | 30 | 46425.000 | 5074.500 | 49745.500 | 3130.000 | 1.026720 | 0.977894–1.221020 | not-applicable | 1.008343 | 1.002992 (0.996791–1.053262) |
| layout | `bplus/layout/map/key-4-bytes/value-4-bytes/working-set/34507/insert/random` | 30 | 19355.500 | 1530.000 | 15975.000 | 1800.500 | 0.821620 | 0.804917–0.843798 | not-applicable | 0.817028 | 1.008221 (1.000125–1.016349) |
| layout | `bplus/layout/map/key-4-bytes/value-4-bytes/working-set/34507/lookup-hit/random/contains-key` | 30 | 156587.000 | 4430.000 | 192368.000 | 9085.000 | 1.229558 | 1.155993–1.268293 | not-applicable | 1.196495 | 1.002974 (1.000030–1.013435) |
| layout | `bplus/layout/map/key-4-bytes/value-4-bytes/working-set/34507/lookup-hit/random/get` | 30 | 159317.000 | 3235.500 | 192698.000 | 9315.500 | 1.201073 | 1.128144–1.252241 | not-applicable | 1.152964 | 1.006762 (0.999475–1.011999) |
| layout | `bplus/layout/map/key-4-bytes/value-4-bytes/working-set/34507/lookup-hit/random/get-value` | 30 | 157412.000 | 3540.000 | 194767.500 | 10700.000 | 1.207226 | 1.155155–1.279492 | not-applicable | 1.207029 | 1.006263 (1.002184–1.009922) |
| layout | `bplus/layout/map/key-4-bytes/value-4-bytes/working-set/34507/lookup-hit/sequential/contains-key` | 30 | 108691.500 | 2574.500 | 88571.500 | 2615.500 | 0.799592 | 0.776733–0.812087 | not-applicable | 0.794841 | 1.008800 (0.996671–1.018158) |
| layout | `bplus/layout/map/key-4-bytes/value-4-bytes/working-set/34507/lookup-hit/sequential/get` | 30 | 108312.000 | 3865.500 | 89226.500 | 4440.000 | 0.808417 | 0.778464–0.850716 | not-applicable | 0.815684 | 1.013028 (1.001601–1.023119) |
| layout | `bplus/layout/map/key-4-bytes/value-4-bytes/working-set/34507/lookup-hit/sequential/get-value` | 30 | 108436.500 | 2165.500 | 87811.000 | 4025.500 | 0.803219 | 0.774129–0.846235 | not-applicable | 0.830791 | 0.990468 (0.980348–0.999284) |
| layout | `bplus/layout/map/key-4-bytes/value-4-bytes/working-set/34507/lookup-hit/skewed-hot/contains-key` | 30 | 76781.000 | 3460.500 | 76101.000 | 5330.000 | 0.999431 | 0.893054–1.074723 | not-applicable | 1.037234 | 0.991792 (0.926777–1.005442) |
| layout | `bplus/layout/map/key-4-bytes/value-4-bytes/working-set/34507/lookup-hit/skewed-hot/get` | 30 | 76141.000 | 4840.000 | 79146.500 | 5859.500 | 0.959167 | 0.936002–1.081065 | not-applicable | 1.065867 | 0.981066 (0.902492–0.992931) |
| layout | `bplus/layout/map/key-4-bytes/value-4-bytes/working-set/34507/lookup-hit/skewed-hot/get-value` | 30 | 77381.000 | 4290.500 | 80316.000 | 5605.000 | 0.965659 | 0.941087–1.054218 | not-applicable | 1.067306 | 0.998083 (0.910567–1.009485) |
| layout | `bplus/layout/map/key-4-bytes/value-4-bytes/working-set/34507/lookup-miss/random/contains-key` | 30 | 157617.000 | 3390.500 | 171502.000 | 8984.500 | 1.046487 | 1.026477–1.133683 | not-applicable | 1.064478 | 1.002390 (0.999822–1.007340) |
| layout | `bplus/layout/map/key-4-bytes/value-4-bytes/working-set/34507/lookup-miss/random/get` | 30 | 160572.000 | 2755.000 | 171177.500 | 7485.500 | 1.061699 | 1.011152–1.115768 | not-applicable | 1.058054 | 1.000622 (0.997947–1.005525) |
| layout | `bplus/layout/map/key-4-bytes/value-4-bytes/working-set/34507/remove/random` | 30 | 25150.500 | 1650.500 | 26485.500 | 2874.500 | 1.056155 | 0.985491–1.089121 | not-applicable | 1.048909 | 1.015060 (1.008319–1.020746) |
| layout | `bplus/layout/map/key-4-bytes/value-4-bytes/working-set/34507/update/random` | 30 | 48741.000 | 1000.000 | 50045.500 | 1675.500 | 1.052580 | 0.982957–1.059019 | not-applicable | 1.041615 | 1.005176 (0.998884–1.008927) |
| layout | `bplus/layout/set/key-32-bytes/working-set/34507/insert/random` | 30 | 14965.000 | 2230.000 | 14605.500 | 1935.000 | 0.992729 | 0.919079–1.035066 | not-applicable | 0.997707 | 1.020687 (1.000238–1.036925) |
| layout | `bplus/layout/set/key-32-bytes/working-set/34507/lookup-hit/random` | 30 | 172747.500 | 3180.500 | 231903.500 | 12980.500 | 1.357154 | 1.233896–1.396198 | not-applicable | 1.324011 | 0.999798 (0.993689–1.003971) |
| layout | `bplus/layout/set/key-32-bytes/working-set/34507/lookup-hit/sequential` | 30 | 104186.000 | 2254.500 | 111281.500 | 3035.500 | 1.068510 | 1.036445–1.101138 | not-applicable | 1.054132 | 0.993006 (0.984054–1.004338) |
| layout | `bplus/layout/set/key-32-bytes/working-set/34507/lookup-hit/skewed-hot` | 30 | 93712.000 | 3375.500 | 102427.000 | 5695.500 | 1.098938 | 1.076249–1.155200 | not-applicable | 1.068993 | 1.008238 (0.993928–1.014870) |
| layout | `bplus/layout/set/key-32-bytes/working-set/34507/lookup-miss/random` | 30 | 191192.500 | 2354.500 | 189422.500 | 9925.000 | 1.000716 | 0.930824–1.044732 | not-applicable | 1.022869 | 0.993859 (0.980981–1.018429) |
| layout | `bplus/layout/set/key-32-bytes/working-set/34507/remove/random` | 30 | 27410.000 | 2410.000 | 24886.000 | 7035.000 | 0.944808 | 0.765716–1.079258 | not-applicable | 0.960191 | 1.001413 (0.991745–1.016112) |
| layout | `bplus/layout/set/key-32-bytes/working-set/34507/update/random` | 30 | 46926.000 | 4935.000 | 54085.000 | 5011.000 | 1.222922 | 1.032460–1.298451 | not-applicable | 1.143669 | 1.004145 (0.990399–1.014891) |
| layout | `bplus/layout/set/key-4-bytes/working-set/34507/insert/random` | 30 | 18455.000 | 1900.500 | 14240.000 | 2190.500 | 0.793535 | 0.779474–0.828705 | not-applicable | 0.810803 | 0.980527 (0.948246–0.999181) |
| layout | `bplus/layout/set/key-4-bytes/working-set/34507/lookup-hit/random` | 30 | 161472.000 | 1545.000 | 201063.000 | 2010.000 | 1.263033 | 1.240652–1.269780 | not-applicable | 1.263063 | 0.987696 (0.972654–1.004745) |
| layout | `bplus/layout/set/key-4-bytes/working-set/34507/lookup-hit/sequential` | 30 | 117172.000 | 2120.000 | 93951.500 | 1244.500 | 0.796579 | 0.785076–0.805096 | not-applicable | 0.806836 | 1.005865 (0.984256–1.009010) |
| layout | `bplus/layout/set/key-4-bytes/working-set/34507/lookup-hit/skewed-hot` | 30 | 94136.000 | 1690.000 | 92322.000 | 1750.000 | 0.968456 | 0.966479–0.985011 | not-applicable | 0.977474 | 0.994901 (0.989274–0.997960) |
| layout | `bplus/layout/set/key-4-bytes/working-set/34507/lookup-miss/random` | 30 | 161517.500 | 2100.500 | 179518.000 | 700.500 | 1.105880 | 1.099088–1.118782 | not-applicable | 1.133808 | 0.965305 (0.956642–0.997213) |
| layout | `bplus/layout/set/key-4-bytes/working-set/34507/remove/random` | 30 | 23145.000 | 1886.000 | 15450.500 | 4144.500 | 0.732772 | 0.543422–0.777409 | not-applicable | 0.730478 | 1.003974 (0.993997–1.016795) |
| layout | `bplus/layout/set/key-4-bytes/working-set/34507/update/random` | 30 | 45530.500 | 890.000 | 46805.500 | 1355.000 | 1.035471 | 1.000942–1.053152 | not-applicable | 1.038159 | 1.004814 (0.997538–1.009000) |
| standard | `bplus/wide-key-value/key-32-bytes/value-32-bytes/insert-ascending/34507` | 30 | 1132516.000 | 12395.500 | 700065.000 | 4509.500 | 0.618134 | 0.612343–0.624371 | not-applicable | 0.618887 | 0.998961 (0.996115–1.007972) |
| standard | `bplus/wide-key-value/key-32-bytes/value-32-bytes/insert-random/34507` | 30 | 2067369.000 | 12480.000 | 2678843.500 | 12370.500 | 1.292321 | 1.289098–1.300469 | not-applicable | 1.283390 | 1.002954 (1.000596–1.006924) |
| standard | `bplus/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/random/insert-ascending/items-34507/queries-4096` | 30 | 179527.500 | 1815.000 | 253839.000 | 11540.000 | 1.386627 | 1.303656–1.446476 | not-applicable | 1.384284 | 1.009117 (1.000588–1.014082) |
| standard | `bplus/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/random/insert-random/items-34507/queries-4096` | 30 | 175528.000 | 2049.500 | 234708.000 | 10305.000 | 1.339131 | 1.249733–1.378337 | not-applicable | 1.359743 | 0.992000 (0.987560–0.997644) |
| standard | `bplus/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/sequential/insert-ascending/items-34507/queries-4096` | 30 | 102457.000 | 2305.000 | 114561.500 | 3190.000 | 1.117317 | 1.077099–1.158112 | not-applicable | 1.117377 | 1.005043 (0.996592–1.012548) |
| standard | `bplus/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/sequential/insert-random/items-34507/queries-4096` | 30 | 100561.000 | 1885.000 | 118066.500 | 1875.500 | 1.157027 | 1.143775–1.195602 | not-applicable | 1.190344 | 0.985884 (0.976377–0.994841) |
| standard | `bplus/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/skewed-hot/insert-ascending/items-34507/queries-4096` | 30 | 90617.000 | 2725.500 | 110997.000 | 4815.500 | 1.241783 | 1.194939–1.292167 | not-applicable | 1.236961 | 1.005794 (0.982496–1.038576) |
| standard | `bplus/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/skewed-hot/insert-random/items-34507/queries-4096` | 30 | 88206.000 | 2265.000 | 103247.000 | 7500.500 | 1.181251 | 1.048134–1.211478 | not-applicable | 1.135004 | 0.991231 (0.985096–0.997598) |
| standard | `bplus/wide-key-value/key-32-bytes/value-32-bytes/lookup-miss/ascending/items-34507/queries-4096` | 30 | 118156.500 | 1764.500 | 85341.000 | 1885.500 | 0.711464 | 0.702390–0.736100 | not-applicable | 0.730769 | 0.991229 (0.974265–1.003053) |
| standard | `bplus/wide-key-value/key-32-bytes/value-32-bytes/lookup-miss/random/items-34507/queries-4096` | 30 | 116531.500 | 1199.500 | 87591.000 | 815.500 | 0.752056 | 0.739747–0.761151 | not-applicable | 0.758180 | 0.984693 (0.978210–0.999600) |
| standard | `bplus/wide-key-value/key-32-bytes/value-32-bytes/remove-random/insert-ascending/34507` | 30 | 2052948.500 | 12325.000 | 2804980.000 | 10040.500 | 1.362839 | 1.360207–1.372271 | not-applicable | 1.387443 | 0.996454 (0.994140–1.000144) |
| standard | `bplus/wide-key-value/key-32-bytes/value-32-bytes/remove-random/insert-random/34507` | 30 | 2075639.000 | 6925.000 | 2730043.500 | 8515.000 | 1.315507 | 1.312606–1.320639 | not-applicable | 1.317936 | 1.000992 (0.999729–1.004986) |
| standard | `bplus/wide-key-value/key-32-bytes/value-32-bytes/remove-sequential/insert-ascending/34507` | 30 | 1122831.000 | 70151.500 | 758151.000 | 5725.000 | 0.682657 | 0.653706–0.715453 | not-applicable | 0.883058 | 0.905394 (0.859782–0.919228) |
| standard | `bplus/wide-key-value/key-32-bytes/value-32-bytes/remove-sequential/insert-random/34507` | 30 | 2080919.000 | 10379.500 | 2739588.500 | 6080.500 | 1.317119 | 1.313265–1.324178 | not-applicable | 1.337509 | 0.999647 (0.998021–1.002636) |
| standard | `bplus/working-set/insert/ascending/34507` | 30 | 991119.000 | 13496.000 | 576973.000 | 3310.000 | 0.583227 | 0.578930–0.585541 | not-applicable | 0.584982 | 0.995953 (0.992264–1.004403) |
| standard | `bplus/working-set/insert/random/34507` | 30 | 1820386.000 | 8694.500 | 2014443.500 | 12855.000 | 1.108279 | 1.103706–1.112107 | not-applicable | 1.110859 | 0.997056 (0.996001–0.999414) |
| standard | `bplus/working-set/insert/reverse/34507` | 30 | 615559.000 | 12240.000 | 468556.500 | 5985.000 | 0.766016 | 0.754558–0.777611 | not-applicable | 0.779467 | 0.997399 (0.991148–1.011305) |
| standard | `bplus/working-set/lookup-hit/random/items-34507/queries-4096` | 30 | 167127.500 | 2610.000 | 210518.000 | 7090.000 | 1.270069 | 1.161219–1.289304 | not-applicable | 1.210431 | 1.015271 (1.007941–1.018662) |
| standard | `bplus/working-set/lookup-hit/sequential/items-34507/queries-4096` | 30 | 116601.500 | 929.500 | 95456.500 | 2864.500 | 0.822412 | 0.807057–0.831194 | not-applicable | 0.819629 | 0.998438 (0.977238–1.006329) |
| standard | `bplus/working-set/lookup-hit/skewed-hot/items-34507/queries-4096` | 30 | 92086.000 | 2190.500 | 88241.500 | 6485.000 | 0.957569 | 0.881755–0.987476 | not-applicable | 0.944505 | 1.002511 (0.997138–1.010247) |
| standard | `bplus/working-set/lookup-miss/sequential/items-34507/queries-4096` | 30 | 119492.000 | 1751.000 | 67736.000 | 4115.000 | 0.558611 | 0.528929–0.587523 | not-applicable | 0.538825 | 0.988387 (0.981547–0.995940) |
| standard | `bplus/working-set/remove-random/34507` | 30 | 2091095.000 | 13251.000 | 2153480.500 | 9940.500 | 1.031816 | 1.026879–1.036319 | not-applicable | 1.027575 | 1.001456 (0.995765–1.004631) |
| standard | `bplus/working-set/remove-sequential/34507` | 30 | 508162.000 | 5080.500 | 449636.500 | 4665.500 | 0.884074 | 0.881227–0.890733 | not-applicable | 0.889969 | 0.999413 (0.991025–1.004178) |

复现：`python3 scripts/bench-tree.py --tree bplus --baseline-commit 4180fc25da6335509f88753b672670d7f1de8636 --working-set small --part all --seed 0x4a6f792120261209`。

## 6. 参考

- [RFC 0003：Collections，尤其 §6.5](../rfcs/RFC-0003-collections.md)
- [现有集合性能计划](collections-performance.md)
- [RFC 0000：allocx](../rfcs/RFC-0000-allocx.md)
