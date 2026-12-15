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

## 4. 尚未解决的边界

大 payload 的满叶分裂在小线程栈下曾触发栈溢出；改用批量叶搬移没有解决该问题。现有测试只覆盖已经验证通过的 payload 范围，不能据此声称任意大 payload 都满足相同栈预算。若继续处理，先单独测量和控制栈占用，再验证失败原子性与所有权。

正式的大工作集性能验收仍待完成。完成前不得宣称 B+ 已通过性能 gate，也不得迁移经典 B-tree 的默认 facade 入口。

## 5. B+ 性能运行记录

本次记录日期：2026-12-15。树 `bplus`，模式 `small`，group `all`，LLC 33,554,432 bytes，seed `0x4a6f792120261209`，CPU affinity `0`。运行方式：six interleaved baseline/candidate rounds。CPU `AMD Ryzen 9 7950X 16-Core Processor`；Rust `1.100.1`；Cargo `cargo 1.100.1 (3acc79c0c 2026-11-05)`；target `x86_64-unknown-linux-gnu`；kernel `Linux 7.3.8-xanmod1`；allocator `System; allocx reports Release default helper and prefix-only System.realloc override with helper fallback for other ranges; std same-capability growth uses GlobalAlloc allocate/copy/deallocate; std native reference uses System.realloc`；optimization `profile=bench;opt-level=3 (Cargo default);debug-assertions=false (Cargo default);codegen-units=default;lto=false (Cargo default);RUSTFLAGS=unset`。所选 allocx tree workload 与标准库逐项配对；正式 timing diagnostics 为 `disabled`。

本次记录 `not-applicable`。small 工作集的 gate 固定为 `not-applicable`。full 工作集的性能条件为 `not-applicable`；整体验收为 `not-applicable`，因为空间成本与独立安全验收不由本 driver 判定。单组运行与 small 运行不产生 gate 结论。

Candidate source fingerprint `53e94d1a6199540c463c2db08c0bdfa17b9567d34ab917c38d6233b2d6c9cc7f`；baseline source fingerprint `53e94d1a6199540c463c2db08c0bdfa17b9567d34ab917c38d6233b2d6c9cc7f`；benchmark fingerprint `7301fa12351ad86e24ce96875c5b2135741a6204099216c8a8f0c43b50dc639f`；measurement fingerprint `bea25383e1d2fed7bd85ec8ff27c167a9786142456787b7fe52de0e5d2f0ba0e`。基线提交：`caba6324762eb297874ad72280f5c6de0caa9f5b`。原始日志、预检 profile、冻结 workload plan 和 JSON 摘要保存在 `/tmp/allocx-tree-20261215T061910Z`。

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
| standard | `bplus-api/map/clear/34507` | 30 | 234552.000 | 1135.500 | 10035.000 | 105.500 | 0.042661 | 0.042489–0.042956 | not-applicable | 0.042649 | 0.995008 (0.990103–1.003003) |
| standard | `bplus-api/map/clone/34507` | 30 | 56820.000 | 630.500 | 39500.500 | 405.000 | 0.698158 | 0.693303–0.708236 | not-applicable | 0.708285 | 0.994790 (0.974205–1.004553) |
| standard | `bplus-api/map/get-mut/34507` | 30 | 693720.500 | 4314.500 | 603974.500 | 3905.500 | 0.873145 | 0.867700–0.878107 | not-applicable | 0.873055 | 0.997164 (0.992527–1.000924) |
| standard | `bplus-api/map/iterate-interleaved-ends/34507` | 30 | 29155.000 | 200.000 | 21760.000 | 40.000 | 0.746777 | 0.743694–0.766004 | not-applicable | 0.783064 | 0.999977 (0.998623–1.001150) |
| standard | `bplus-api/map/iterate-nth-back/34507` | 30 | 14896.938 | 82.500 | 1238.812 | 8.125 | 0.082811 | 0.081737–0.083411 | not-applicable | 0.082044 | 0.999939 (0.963397–1.009240) |
| standard | `bplus-api/map/iterate-nth/34507` | 30 | 15547.200 | 123.900 | 2003.000 | 58.000 | 0.127670 | 0.125830–0.131484 | not-applicable | 0.134435 | 1.015968 (0.973418–1.021441) |
| standard | `bplus-api/map/iterate/34507` | 30 | 25590.000 | 134.500 | 15335.000 | 275.000 | 0.600961 | 0.591251–0.607764 | not-applicable | 0.600195 | 1.000605 (0.992131–1.011517) |
| standard | `bplus-api/map/pop-first/34507` | 30 | 525014.000 | 4715.000 | 270412.000 | 7150.000 | 0.509383 | 0.504470–0.514420 | not-applicable | 0.501462 | 0.993976 (0.980221–1.017882) |
| standard | `bplus-api/map/pop-last/34507` | 30 | 528004.000 | 4850.000 | 137386.000 | 1260.000 | 0.261845 | 0.258483–0.265138 | not-applicable | 0.257732 | 1.000697 (0.996283–1.010288) |
| standard | `bplus-api/map/range-hit/34507` | 30 | 16087.500 | 60.250 | 8202.500 | 42.500 | 0.511667 | 0.509293–0.513119 | not-applicable | 0.510555 | 1.005510 (0.999052–1.013143) |
| standard | `bplus-api/map/range-miss/34507` | 30 | 39.331 | 3.363 | 29.835 | 0.560 | 0.784522 | 0.754770–0.814926 | not-applicable | 0.675211 | 1.027291 (1.010094–1.043795) |
| standard | `bplus-api/map/range-nth-back/34507` | 30 | 7011.298 | 36.378 | 709.615 | 3.699 | 0.101152 | 0.100707–0.101542 | not-applicable | 0.101483 | 0.999769 (0.982465–1.004540) |
| standard | `bplus-api/map/range-nth/34507` | 30 | 8032.868 | 52.314 | 865.000 | 16.409 | 0.108423 | 0.106923–0.109537 | not-applicable | 0.108051 | 1.003129 (0.992981–1.026344) |
| standard | `bplus-api/set/iterate-interleaved-ends/34507` | 30 | 25655.000 | 180.500 | 18440.000 | 50.000 | 0.717703 | 0.715226–0.719336 | not-applicable | 0.715362 | 1.000000 (0.996246–1.001898) |
| standard | `bplus-api/set/iterate-nth-back/34507` | 30 | 14829.556 | 69.500 | 1147.222 | 10.000 | 0.077229 | 0.076825–0.077828 | not-applicable | 0.076880 | 1.002075 (0.995838–1.015945) |
| standard | `bplus-api/set/iterate-nth/34507` | 30 | 10273.298 | 93.500 | 1610.083 | 88.250 | 0.153445 | 0.146013–0.160931 | not-applicable | 0.150907 | 1.037594 (1.000006–1.054355) |
| standard | `bplus-api/set/iterate/34507` | 30 | 20415.000 | 65.000 | 12825.000 | 105.000 | 0.626572 | 0.623611–0.631617 | not-applicable | 0.623990 | 1.001940 (0.997237–1.004367) |
| standard | `bplus-api/set/pop-first/34507` | 30 | 406713.000 | 4480.000 | 259817.000 | 11155.000 | 0.644617 | 0.627522–0.653226 | not-applicable | 0.633054 | 0.991638 (0.960315–1.021223) |
| standard | `bplus-api/set/pop-last/34507` | 30 | 410763.000 | 2555.000 | 140601.000 | 730.000 | 0.342417 | 0.341151–0.344241 | not-applicable | 0.338707 | 0.992723 (0.989122–1.000642) |
| standard | `bplus-api/set/range-hit/34507` | 30 | 10027.500 | 70.000 | 6522.750 | 30.000 | 0.650313 | 0.646425–0.651708 | not-applicable | 0.650862 | 0.998111 (0.996160–1.001899) |
| standard | `bplus-api/set/range-miss/34507` | 30 | 32.006 | 0.747 | 29.737 | 1.240 | 0.909207 | 0.858000–0.994721 | not-applicable | 0.888851 | 1.041969 (1.006270–1.093145) |
| standard | `bplus-api/set/range-nth-back/34507` | 30 | 7160.000 | 31.785 | 661.905 | 11.845 | 0.092345 | 0.091308–0.093572 | not-applicable | 0.091570 | 1.016756 (1.000000–1.031871) |
| standard | `bplus-api/set/range-nth/34507` | 30 | 6270.357 | 47.143 | 717.500 | 11.593 | 0.113483 | 0.111861–0.114406 | not-applicable | 0.112632 | 0.993246 (0.971322–1.005609) |
| standard | `bplus-set/working-set/insert/ascending/34507` | 30 | 970437.000 | 4054.500 | 552359.500 | 4555.000 | 0.567783 | 0.565706–0.570615 | not-applicable | 0.561987 | 1.002695 (0.996918–1.008073) |
| standard | `bplus-set/working-set/insert/random/34507` | 30 | 1677572.500 | 6645.500 | 1952220.000 | 7834.500 | 1.160620 | 1.156598–1.163792 | not-applicable | 1.159737 | 0.996392 (0.994252–0.999086) |
| standard | `bplus-set/working-set/insert/reverse/34507` | 30 | 603734.000 | 7219.500 | 455858.000 | 12145.000 | 0.749519 | 0.743951–0.763050 | not-applicable | 0.759809 | 0.992998 (0.969241–1.011792) |
| standard | `bplus-set/working-set/lookup-hit/random/items-34507/queries-4096` | 30 | 157366.500 | 2945.500 | 139916.000 | 8110.000 | 0.872647 | 0.825503–0.927335 | not-applicable | 0.879267 | 0.982808 (0.978121–0.999240) |
| standard | `bplus-set/working-set/lookup-hit/sequential/items-34507/queries-4096` | 30 | 114525.500 | 1489.500 | 81466.000 | 2610.000 | 0.695494 | 0.685321–0.727987 | not-applicable | 0.709458 | 0.979724 (0.968598–0.993788) |
| standard | `bplus-set/working-set/lookup-hit/skewed-hot/items-34507/queries-4096` | 30 | 91756.000 | 1645.000 | 75925.000 | 5595.000 | 0.803190 | 0.755939–0.864027 | not-applicable | 0.801640 | 1.008712 (0.998723–1.016021) |
| standard | `bplus-set/working-set/lookup-miss/sequential/items-34507/queries-4096` | 30 | 117380.500 | 1885.000 | 86616.000 | 1870.000 | 0.732558 | 0.706632–0.752804 | not-applicable | 0.731940 | 0.993441 (0.990329–0.995517) |
| standard | `bplus-set/working-set/remove-random/34507` | 30 | 1659068.000 | 11945.000 | 1965259.500 | 4315.500 | 1.186716 | 1.178169–1.191578 | not-applicable | 1.187066 | 0.996193 (0.992948–0.998664) |
| standard | `bplus-set/working-set/remove-sequential/34507` | 30 | 442258.000 | 9689.500 | 381368.000 | 4805.000 | 0.870709 | 0.841116–0.879555 | not-applicable | 0.864944 | 1.005099 (0.998859–1.014105) |
| standard | `bplus/costly-ord/key-4-bytes/value-32-bytes/insert-ascending/34507` | 30 | 6632520.000 | 10275.000 | 2884746.500 | 6705.500 | 0.434756 | 0.434070–0.436109 | not-applicable | 0.434304 | 0.999054 (0.996049–1.000365) |
| standard | `bplus/costly-ord/key-4-bytes/value-32-bytes/insert-random/34507` | 30 | 4950912.000 | 11029.500 | 3556866.500 | 6054.500 | 0.717834 | 0.717079–0.719248 | not-applicable | 0.717706 | 0.999956 (0.997850–1.001308) |
| standard | `bplus/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/random/insert-ascending/items-34507/queries-4096` | 30 | 568900.000 | 5040.500 | 434578.000 | 3369.500 | 0.756720 | 0.754676–0.771442 | not-applicable | 0.756554 | 1.001105 (0.998713–1.002679) |
| standard | `bplus/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/random/insert-random/items-34507/queries-4096` | 30 | 570339.000 | 4355.000 | 410268.500 | 3590.500 | 0.720071 | 0.713144–0.725662 | not-applicable | 0.712922 | 0.999877 (0.998014–1.003940) |
| standard | `bplus/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/sequential/insert-ascending/items-34507/queries-4096` | 30 | 531269.000 | 2524.500 | 374458.000 | 2335.000 | 0.701379 | 0.697783–0.707546 | not-applicable | 0.703249 | 1.001119 (0.999682–1.001544) |
| standard | `bplus/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/sequential/insert-random/items-34507/queries-4096` | 30 | 529273.500 | 2519.500 | 347987.500 | 890.000 | 0.654330 | 0.652761–0.659065 | not-applicable | 0.655161 | 0.999198 (0.995922–1.001020) |
| standard | `bplus/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/skewed-hot/insert-ascending/items-34507/queries-4096` | 30 | 341672.500 | 1584.500 | 280387.000 | 380.000 | 0.820416 | 0.815695–0.822483 | not-applicable | 0.819818 | 0.999982 (0.997699–1.000910) |
| standard | `bplus/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/skewed-hot/insert-random/items-34507/queries-4096` | 30 | 343072.500 | 2005.500 | 353682.500 | 1055.000 | 1.034628 | 1.025450–1.036124 | not-applicable | 1.027600 | 1.003378 (1.001402–1.004156) |
| standard | `bplus/costly-ord/key-4-bytes/value-32-bytes/lookup-miss/ascending/items-34507/queries-4096` | 30 | 552694.000 | 3395.000 | 390808.000 | 2085.000 | 0.704468 | 0.700667–0.713075 | not-applicable | 0.709223 | 1.000565 (1.000103–1.001583) |
| standard | `bplus/costly-ord/key-4-bytes/value-32-bytes/lookup-miss/random/items-34507/queries-4096` | 30 | 552339.000 | 2480.000 | 361472.500 | 1939.500 | 0.656359 | 0.650448–0.659104 | not-applicable | 0.653041 | 1.001120 (0.999107–1.002833) |
| standard | `bplus/costly-ord/key-4-bytes/value-32-bytes/remove-random/insert-ascending/34507` | 30 | 4962846.500 | 9836.000 | 3647368.000 | 9550.000 | 0.734340 | 0.732763–0.737895 | not-applicable | 0.735557 | 0.995959 (0.994377–0.999419) |
| standard | `bplus/costly-ord/key-4-bytes/value-32-bytes/remove-random/insert-random/34507` | 30 | 4970512.000 | 17910.000 | 3597201.500 | 9374.000 | 0.724801 | 0.723298–0.726304 | not-applicable | 0.724946 | 1.001481 (0.999732–1.004071) |
| standard | `bplus/costly-ord/key-4-bytes/value-32-bytes/remove-sequential/insert-ascending/34507` | 30 | 1617472.000 | 9505.000 | 1519656.500 | 10540.000 | 0.945922 | 0.939007–0.953059 | not-applicable | 0.955070 | 1.000241 (0.993965–1.009142) |
| standard | `bplus/costly-ord/key-4-bytes/value-32-bytes/remove-sequential/insert-random/34507` | 30 | 4960291.500 | 10435.000 | 3596062.000 | 6370.000 | 0.724976 | 0.723005–0.725674 | not-applicable | 0.723833 | 0.999468 (0.997890–1.001383) |
| layout | `bplus/layout/map/key-32-bytes/value-32-bytes/working-set/34507/insert/random` | 30 | 22345.000 | 1120.000 | 18680.500 | 930.500 | 0.850742 | 0.814665–0.874775 | not-applicable | 0.875058 | 0.974277 (0.966827–0.982415) |
| layout | `bplus/layout/map/key-32-bytes/value-32-bytes/working-set/34507/lookup-hit/random/contains-key` | 30 | 170386.500 | 2890.000 | 229726.000 | 10129.500 | 1.289163 | 1.281831–1.406198 | not-applicable | 1.323590 | 1.002493 (0.999793–1.006800) |
| layout | `bplus/layout/map/key-32-bytes/value-32-bytes/working-set/34507/lookup-hit/random/get` | 30 | 172246.000 | 2945.000 | 236407.000 | 12090.000 | 1.387175 | 1.284308–1.421741 | not-applicable | 1.351136 | 1.009788 (1.002592–1.022999) |
| layout | `bplus/layout/map/key-32-bytes/value-32-bytes/working-set/34507/lookup-hit/random/get-value` | 30 | 177156.500 | 3590.000 | 247727.000 | 11930.000 | 1.427321 | 1.319277–1.453836 | not-applicable | 1.378906 | 1.019093 (1.002683–1.034706) |
| layout | `bplus/layout/map/key-32-bytes/value-32-bytes/working-set/34507/lookup-hit/sequential/contains-key` | 30 | 101765.500 | 1980.500 | 112840.500 | 3115.000 | 1.108745 | 1.094119–1.124897 | not-applicable | 1.090459 | 1.017912 (0.995335–1.035841) |
| layout | `bplus/layout/map/key-32-bytes/value-32-bytes/working-set/34507/lookup-hit/sequential/get` | 30 | 106825.000 | 1850.000 | 111846.000 | 2255.000 | 1.058613 | 1.029530–1.075818 | not-applicable | 1.039780 | 1.020243 (1.008668–1.024717) |
| layout | `bplus/layout/map/key-32-bytes/value-32-bytes/working-set/34507/lookup-hit/sequential/get-value` | 30 | 106735.500 | 1834.500 | 120601.000 | 1260.000 | 1.131568 | 1.111301–1.143829 | not-applicable | 1.125839 | 1.002255 (0.993981–1.010792) |
| layout | `bplus/layout/map/key-32-bytes/value-32-bytes/working-set/34507/lookup-hit/skewed-hot/contains-key` | 30 | 83066.000 | 3234.500 | 106491.000 | 2430.000 | 1.275134 | 1.258515–1.321111 | not-applicable | 1.276700 | 1.003800 (0.994103–1.024809) |
| layout | `bplus/layout/map/key-32-bytes/value-32-bytes/working-set/34507/lookup-hit/skewed-hot/get` | 30 | 85696.000 | 2695.500 | 108441.000 | 3450.000 | 1.246786 | 1.227065–1.262717 | not-applicable | 1.232834 | 1.017983 (1.006008–1.025613) |
| layout | `bplus/layout/map/key-32-bytes/value-32-bytes/working-set/34507/lookup-hit/skewed-hot/get-value` | 30 | 88696.000 | 2200.500 | 111921.000 | 4545.000 | 1.242560 | 1.210582–1.296055 | not-applicable | 1.252350 | 1.011548 (0.997893–1.020500) |
| layout | `bplus/layout/map/key-32-bytes/value-32-bytes/working-set/34507/lookup-miss/random/contains-key` | 30 | 185906.000 | 2405.000 | 202851.500 | 8770.000 | 1.084086 | 1.015857–1.106913 | not-applicable | 1.035001 | 1.002789 (0.999261–1.010126) |
| layout | `bplus/layout/map/key-32-bytes/value-32-bytes/working-set/34507/lookup-miss/random/get` | 30 | 183611.500 | 3675.000 | 199306.500 | 9195.500 | 1.054137 | 1.015125–1.102325 | not-applicable | 1.054624 | 1.007686 (1.000725–1.018729) |
| layout | `bplus/layout/map/key-32-bytes/value-32-bytes/working-set/34507/remove/random` | 30 | 31060.000 | 1920.500 | 28090.500 | 6754.500 | 0.914115 | 0.763904–1.002291 | not-applicable | 0.868110 | 1.045212 (1.006113–1.055405) |
| layout | `bplus/layout/map/key-32-bytes/value-32-bytes/working-set/34507/update/random` | 30 | 54335.000 | 3335.500 | 62206.000 | 3635.500 | 1.155165 | 1.064667–1.252009 | not-applicable | 1.116263 | 1.004755 (0.998419–1.011657) |
| layout | `bplus/layout/map/key-32-bytes/value-4-bytes/working-set/34507/insert/random` | 30 | 21200.000 | 920.000 | 18720.000 | 1105.000 | 0.876949 | 0.870159–0.892162 | not-applicable | 0.881380 | 0.994725 (0.985516–1.002692) |
| layout | `bplus/layout/map/key-32-bytes/value-4-bytes/working-set/34507/lookup-hit/random/contains-key` | 30 | 173146.000 | 2980.500 | 231737.000 | 12375.500 | 1.339279 | 1.243476–1.391804 | not-applicable | 1.310775 | 1.000299 (0.995317–1.003331) |
| layout | `bplus/layout/map/key-32-bytes/value-4-bytes/working-set/34507/lookup-hit/random/get` | 30 | 165456.000 | 2700.000 | 226786.500 | 9430.500 | 1.336978 | 1.321769–1.453210 | not-applicable | 1.374998 | 1.001341 (0.994506–1.007377) |
| layout | `bplus/layout/map/key-32-bytes/value-4-bytes/working-set/34507/lookup-hit/random/get-value` | 30 | 172407.000 | 3080.000 | 238421.500 | 11194.500 | 1.381676 | 1.297079–1.437072 | not-applicable | 1.362854 | 0.992590 (0.981597–1.000996) |
| layout | `bplus/layout/map/key-32-bytes/value-4-bytes/working-set/34507/lookup-hit/sequential/contains-key` | 30 | 111475.500 | 1005.000 | 112121.000 | 2055.000 | 1.009692 | 0.989730–1.016857 | not-applicable | 1.022883 | 0.994356 (0.973682–1.002366) |
| layout | `bplus/layout/map/key-32-bytes/value-4-bytes/working-set/34507/lookup-hit/sequential/get` | 30 | 99761.000 | 1660.000 | 112390.500 | 1185.500 | 1.116535 | 1.089183–1.142687 | not-applicable | 1.128284 | 0.993022 (0.981596–1.005151) |
| layout | `bplus/layout/map/key-32-bytes/value-4-bytes/working-set/34507/lookup-hit/sequential/get-value` | 30 | 109941.000 | 545.000 | 113221.000 | 1330.000 | 1.032693 | 1.021313–1.042837 | not-applicable | 1.037440 | 0.995918 (0.980237–1.005459) |
| layout | `bplus/layout/map/key-32-bytes/value-4-bytes/working-set/34507/lookup-hit/skewed-hot/contains-key` | 30 | 87100.000 | 1620.500 | 105016.000 | 3755.000 | 1.181830 | 1.155099–1.226745 | not-applicable | 1.175175 | 1.000900 (0.996259–1.008884) |
| layout | `bplus/layout/map/key-32-bytes/value-4-bytes/working-set/34507/lookup-hit/skewed-hot/get` | 30 | 82555.000 | 1785.000 | 106466.000 | 4785.500 | 1.259491 | 1.232394–1.319859 | not-applicable | 1.248766 | 1.006685 (0.997261–1.031117) |
| layout | `bplus/layout/map/key-32-bytes/value-4-bytes/working-set/34507/lookup-hit/skewed-hot/get-value` | 30 | 88920.500 | 2735.500 | 109125.500 | 4020.500 | 1.204423 | 1.184183–1.253134 | not-applicable | 1.230240 | 1.004170 (0.992825–1.012021) |
| layout | `bplus/layout/map/key-32-bytes/value-4-bytes/working-set/34507/lookup-miss/random/contains-key` | 30 | 185111.500 | 3595.500 | 190876.000 | 8495.500 | 1.015048 | 1.002949–1.077048 | not-applicable | 1.037706 | 0.992839 (0.979815–0.998413) |
| layout | `bplus/layout/map/key-32-bytes/value-4-bytes/working-set/34507/lookup-miss/random/get` | 30 | 177191.500 | 2355.500 | 191516.500 | 8080.000 | 1.087342 | 1.033517–1.134736 | not-applicable | 1.073296 | 0.995684 (0.992845–1.004015) |
| layout | `bplus/layout/map/key-32-bytes/value-4-bytes/working-set/34507/remove/random` | 30 | 28280.500 | 2725.000 | 31540.500 | 3725.000 | 1.249301 | 0.984425–1.279201 | not-applicable | 1.191000 | 0.993177 (0.961920–1.003133) |
| layout | `bplus/layout/map/key-32-bytes/value-4-bytes/working-set/34507/update/random` | 30 | 52210.500 | 2655.000 | 62500.500 | 3715.500 | 1.198384 | 1.116276–1.291288 | not-applicable | 1.175134 | 1.008936 (1.002875–1.018133) |
| layout | `bplus/layout/map/key-4-bytes/value-32-bytes/working-set/34507/insert/random` | 30 | 20925.000 | 1444.500 | 17005.000 | 1675.500 | 0.809902 | 0.796613–0.820420 | not-applicable | 0.811186 | 1.003267 (0.999516–1.009827) |
| layout | `bplus/layout/map/key-4-bytes/value-32-bytes/working-set/34507/lookup-hit/random/contains-key` | 30 | 142901.000 | 3710.000 | 143081.000 | 7300.000 | 0.957606 | 0.932026–1.011376 | not-applicable | 0.950067 | 1.004052 (1.000020–1.006407) |
| layout | `bplus/layout/map/key-4-bytes/value-32-bytes/working-set/34507/lookup-hit/random/get` | 30 | 149356.000 | 4400.000 | 147931.000 | 6805.000 | 0.946923 | 0.926630–1.015341 | not-applicable | 0.952342 | 1.003792 (0.999104–1.010365) |
| layout | `bplus/layout/map/key-4-bytes/value-32-bytes/working-set/34507/lookup-hit/random/get-value` | 30 | 155317.000 | 5736.000 | 170801.000 | 7230.000 | 1.012800 | 0.989950–1.122426 | not-applicable | 1.004028 | 0.999541 (0.991848–1.004920) |
| layout | `bplus/layout/map/key-4-bytes/value-32-bytes/working-set/34507/lookup-hit/sequential/contains-key` | 30 | 106006.000 | 3385.500 | 81751.000 | 4781.000 | 0.731169 | 0.707289–0.784402 | not-applicable | 0.725719 | 1.007265 (0.998204–1.017146) |
| layout | `bplus/layout/map/key-4-bytes/value-32-bytes/working-set/34507/lookup-hit/sequential/get` | 30 | 108895.000 | 2514.500 | 82365.000 | 2994.500 | 0.729161 | 0.720572–0.776270 | not-applicable | 0.726405 | 0.993945 (0.990833–1.002415) |
| layout | `bplus/layout/map/key-4-bytes/value-32-bytes/working-set/34507/lookup-hit/sequential/get-value` | 30 | 110186.000 | 3925.500 | 98965.500 | 2540.500 | 0.897953 | 0.884265–0.911835 | not-applicable | 0.895259 | 1.006300 (1.003014–1.013199) |
| layout | `bplus/layout/map/key-4-bytes/value-32-bytes/working-set/34507/lookup-hit/skewed-hot/contains-key` | 30 | 78556.000 | 2470.500 | 70935.500 | 3920.000 | 0.889630 | 0.856138–0.941961 | not-applicable | 0.881826 | 0.997332 (0.991220–1.002441) |
| layout | `bplus/layout/map/key-4-bytes/value-32-bytes/working-set/34507/lookup-hit/skewed-hot/get` | 30 | 79866.000 | 2445.000 | 73690.500 | 3635.000 | 0.909893 | 0.889756–0.948074 | not-applicable | 0.908690 | 1.000495 (0.985426–1.009726) |
| layout | `bplus/layout/map/key-4-bytes/value-32-bytes/working-set/34507/lookup-hit/skewed-hot/get-value` | 30 | 79190.000 | 2434.500 | 78605.500 | 4504.500 | 0.953139 | 0.931569–1.005414 | not-applicable | 0.936127 | 1.007043 (1.004280–1.011913) |
| layout | `bplus/layout/map/key-4-bytes/value-32-bytes/working-set/34507/lookup-miss/random/contains-key` | 30 | 143656.000 | 3340.000 | 119561.000 | 2245.500 | 0.819091 | 0.803553–0.836121 | not-applicable | 0.827897 | 1.000630 (0.993608–1.004012) |
| layout | `bplus/layout/map/key-4-bytes/value-32-bytes/working-set/34507/lookup-miss/random/get` | 30 | 152021.000 | 2615.000 | 117051.000 | 1480.000 | 0.767080 | 0.750486–0.777699 | not-applicable | 0.772393 | 1.001449 (0.997064–1.004512) |
| layout | `bplus/layout/map/key-4-bytes/value-32-bytes/working-set/34507/remove/random` | 30 | 27695.000 | 1770.500 | 26665.000 | 2755.000 | 0.982447 | 0.903188–1.021488 | not-applicable | 0.989486 | 0.996444 (0.991116–1.001638) |
| layout | `bplus/layout/map/key-4-bytes/value-32-bytes/working-set/34507/update/random` | 30 | 46585.000 | 4289.500 | 46480.500 | 2875.000 | 0.952876 | 0.904976–1.141032 | not-applicable | 0.921753 | 0.996827 (0.994559–1.000883) |
| layout | `bplus/layout/map/key-4-bytes/value-4-bytes/working-set/34507/insert/random` | 30 | 19950.000 | 1370.000 | 15735.000 | 1245.000 | 0.803772 | 0.795069–0.818856 | not-applicable | 0.803294 | 1.000884 (0.993925–1.006877) |
| layout | `bplus/layout/map/key-4-bytes/value-4-bytes/working-set/34507/lookup-hit/random/contains-key` | 30 | 137056.500 | 4320.500 | 137441.000 | 8960.500 | 0.948926 | 0.934492–0.981554 | not-applicable | 0.940038 | 1.004647 (1.003172–1.008221) |
| layout | `bplus/layout/map/key-4-bytes/value-4-bytes/working-set/34507/lookup-hit/random/get` | 30 | 138871.000 | 2715.000 | 141146.000 | 6615.000 | 0.964296 | 0.949075–1.032382 | not-applicable | 0.951864 | 1.005386 (1.000516–1.010905) |
| layout | `bplus/layout/map/key-4-bytes/value-4-bytes/working-set/34507/lookup-hit/random/get-value` | 30 | 137966.000 | 4535.000 | 139531.000 | 5520.000 | 0.986008 | 0.965546–1.048865 | not-applicable | 0.974502 | 1.002995 (0.999997–1.004838) |
| layout | `bplus/layout/map/key-4-bytes/value-4-bytes/working-set/34507/lookup-hit/sequential/contains-key` | 30 | 99256.000 | 2240.000 | 80226.000 | 2385.000 | 0.785027 | 0.770740–0.808001 | not-applicable | 0.777386 | 1.016576 (1.007506–1.023330) |
| layout | `bplus/layout/map/key-4-bytes/value-4-bytes/working-set/34507/lookup-hit/sequential/get` | 30 | 100706.000 | 2035.000 | 82375.000 | 2709.500 | 0.811884 | 0.792996–0.835872 | not-applicable | 0.801154 | 1.006010 (0.998796–1.015449) |
| layout | `bplus/layout/map/key-4-bytes/value-4-bytes/working-set/34507/lookup-hit/sequential/get-value` | 30 | 100326.000 | 4120.500 | 81760.500 | 2425.000 | 0.806829 | 0.790600–0.817934 | not-applicable | 0.801228 | 1.002392 (0.995988–1.020384) |
| layout | `bplus/layout/map/key-4-bytes/value-4-bytes/working-set/34507/lookup-hit/skewed-hot/contains-key` | 30 | 75381.000 | 2100.000 | 72231.000 | 4225.000 | 0.919269 | 0.909764–0.970661 | not-applicable | 0.914404 | 1.001409 (0.999405–1.006476) |
| layout | `bplus/layout/map/key-4-bytes/value-4-bytes/working-set/34507/lookup-hit/skewed-hot/get` | 30 | 77525.500 | 2120.500 | 73310.500 | 4060.000 | 0.914011 | 0.895958–0.974391 | not-applicable | 0.933523 | 0.995870 (0.984601–1.007847) |
| layout | `bplus/layout/map/key-4-bytes/value-4-bytes/working-set/34507/lookup-hit/skewed-hot/get-value` | 30 | 77335.000 | 2209.500 | 73960.500 | 3380.000 | 0.935029 | 0.897611–0.988974 | not-applicable | 0.951704 | 0.988108 (0.980084–1.008162) |
| layout | `bplus/layout/map/key-4-bytes/value-4-bytes/working-set/34507/lookup-miss/random/contains-key` | 30 | 136176.000 | 2780.500 | 112471.000 | 1300.000 | 0.822877 | 0.794260–0.831875 | not-applicable | 0.818315 | 1.005717 (1.004674–1.011167) |
| layout | `bplus/layout/map/key-4-bytes/value-4-bytes/working-set/34507/lookup-miss/random/get` | 30 | 139361.000 | 3065.000 | 111605.500 | 1310.000 | 0.789704 | 0.771732–0.802653 | not-applicable | 0.775834 | 1.006725 (1.000544–1.013697) |
| layout | `bplus/layout/map/key-4-bytes/value-4-bytes/working-set/34507/remove/random` | 30 | 25305.000 | 2020.000 | 24745.000 | 2459.500 | 0.982770 | 0.957780–1.016061 | not-applicable | 0.994048 | 0.998483 (0.992696–1.002836) |
| layout | `bplus/layout/map/key-4-bytes/value-4-bytes/working-set/34507/update/random` | 30 | 48225.500 | 1029.500 | 49060.000 | 1749.500 | 1.028178 | 0.979587–1.042728 | not-applicable | 1.015222 | 0.999442 (0.995845–1.014607) |
| layout | `bplus/layout/set/key-32-bytes/working-set/34507/insert/random` | 30 | 16715.000 | 934.500 | 16430.000 | 865.000 | 0.989690 | 0.965496–1.008973 | not-applicable | 0.975062 | 1.012445 (0.988908–1.025389) |
| layout | `bplus/layout/set/key-32-bytes/working-set/34507/lookup-hit/random` | 30 | 171131.000 | 4020.000 | 232542.000 | 11720.000 | 1.303225 | 1.266414–1.410053 | not-applicable | 1.357089 | 1.007201 (0.999174–1.010030) |
| layout | `bplus/layout/set/key-32-bytes/working-set/34507/lookup-hit/sequential` | 30 | 103055.500 | 2135.500 | 114461.000 | 1574.500 | 1.101863 | 1.095611–1.109130 | not-applicable | 1.114728 | 0.999809 (0.983274–1.008515) |
| layout | `bplus/layout/set/key-32-bytes/working-set/34507/lookup-hit/skewed-hot` | 30 | 92070.500 | 2759.500 | 105491.000 | 4220.000 | 1.136501 | 1.116272–1.176635 | not-applicable | 1.132533 | 1.006639 (0.986689–1.015893) |
| layout | `bplus/layout/set/key-32-bytes/working-set/34507/lookup-miss/random` | 30 | 187256.500 | 2955.000 | 196552.000 | 8270.500 | 1.032555 | 0.981260–1.080053 | not-applicable | 1.077827 | 0.991431 (0.979805–1.001474) |
| layout | `bplus/layout/set/key-32-bytes/working-set/34507/remove/random` | 30 | 25290.000 | 2100.000 | 25200.500 | 5485.000 | 0.970540 | 0.895409–1.091932 | not-applicable | 0.972674 | 1.002984 (0.998314–1.010497) |
| layout | `bplus/layout/set/key-32-bytes/working-set/34507/update/random` | 30 | 47050.000 | 3120.000 | 54520.500 | 6070.000 | 1.259913 | 1.047184–1.285875 | not-applicable | 1.152576 | 1.008357 (0.989061–1.019421) |
| layout | `bplus/layout/set/key-4-bytes/working-set/34507/insert/random` | 30 | 18285.000 | 1290.000 | 15015.000 | 1695.000 | 0.833379 | 0.815480–0.872360 | not-applicable | 0.815652 | 1.010568 (1.006371–1.018059) |
| layout | `bplus/layout/set/key-4-bytes/working-set/34507/lookup-hit/random` | 30 | 156886.000 | 2384.500 | 144026.000 | 1660.000 | 0.918593 | 0.911464–0.921634 | not-applicable | 0.915500 | 1.004639 (0.993727–1.010753) |
| layout | `bplus/layout/set/key-4-bytes/working-set/34507/lookup-hit/sequential` | 30 | 112965.500 | 1980.000 | 81755.500 | 455.500 | 0.723700 | 0.718338–0.731207 | not-applicable | 0.732591 | 0.998480 (0.971737–1.002329) |
| layout | `bplus/layout/set/key-4-bytes/working-set/34507/lookup-hit/skewed-hot` | 30 | 92031.000 | 1515.000 | 86440.500 | 570.500 | 0.940873 | 0.927366–0.948126 | not-applicable | 0.937262 | 1.008090 (1.001758–1.011125) |
| layout | `bplus/layout/set/key-4-bytes/working-set/34507/lookup-miss/random` | 30 | 161066.000 | 3365.000 | 112115.500 | 534.500 | 0.700231 | 0.687441–0.705491 | not-applicable | 0.700346 | 1.001207 (0.993302–1.007098) |
| layout | `bplus/layout/set/key-4-bytes/working-set/34507/remove/random` | 30 | 23190.500 | 2310.500 | 15550.500 | 4594.500 | 0.720915 | 0.593585–0.790553 | not-applicable | 0.690239 | 1.020872 (1.000155–1.034560) |
| layout | `bplus/layout/set/key-4-bytes/working-set/34507/update/random` | 30 | 45020.000 | 665.000 | 45545.500 | 1530.500 | 1.024359 | 0.988789–1.041970 | not-applicable | 1.017831 | 1.002125 (0.995284–1.007084) |
| standard | `bplus/wide-key-value/key-32-bytes/value-32-bytes/insert-ascending/34507` | 30 | 1232989.000 | 10646.000 | 699165.000 | 5150.500 | 0.569409 | 0.562615–0.573791 | not-applicable | 0.572468 | 0.992670 (0.989266–1.000477) |
| standard | `bplus/wide-key-value/key-32-bytes/value-32-bytes/insert-random/34507` | 30 | 2119065.500 | 9070.500 | 2716160.500 | 13090.000 | 1.284316 | 1.280245–1.289669 | not-applicable | 1.275447 | 1.002807 (0.999612–1.007308) |
| standard | `bplus/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/random/insert-ascending/items-34507/queries-4096` | 30 | 183446.500 | 4680.500 | 244482.000 | 11686.000 | 1.319467 | 1.310633–1.360581 | not-applicable | 1.326910 | 0.999063 (0.988848–1.005016) |
| standard | `bplus/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/random/insert-random/items-34507/queries-4096` | 30 | 186766.500 | 4529.500 | 235737.000 | 9049.500 | 1.248898 | 1.224966–1.266058 | not-applicable | 1.259230 | 0.999662 (0.995787–1.008548) |
| standard | `bplus/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/sequential/insert-ascending/items-34507/queries-4096` | 30 | 112091.000 | 2125.000 | 114486.000 | 1830.500 | 1.022665 | 1.008530–1.036364 | not-applicable | 1.010469 | 1.008114 (0.996127–1.016661) |
| standard | `bplus/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/sequential/insert-random/items-34507/queries-4096` | 30 | 111446.000 | 2460.000 | 118896.000 | 2365.000 | 1.059575 | 1.040293–1.082538 | not-applicable | 1.058000 | 0.996968 (0.986291–1.004982) |
| standard | `bplus/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/skewed-hot/insert-ascending/items-34507/queries-4096` | 30 | 95086.000 | 1604.500 | 109801.000 | 3629.500 | 1.156334 | 1.124372–1.164304 | not-applicable | 1.151936 | 0.997510 (0.991101–1.002528) |
| standard | `bplus/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/skewed-hot/insert-random/items-34507/queries-4096` | 30 | 95695.000 | 1865.000 | 104281.000 | 2980.000 | 1.081544 | 1.071018–1.101088 | not-applicable | 1.079863 | 1.017963 (1.001702–1.025160) |
| standard | `bplus/wide-key-value/key-32-bytes/value-32-bytes/lookup-miss/ascending/items-34507/queries-4096` | 30 | 128471.000 | 4940.000 | 87650.500 | 2139.500 | 0.693257 | 0.655549–0.739760 | not-applicable | 0.678096 | 0.998193 (0.993126–1.008271) |
| standard | `bplus/wide-key-value/key-32-bytes/value-32-bytes/lookup-miss/random/items-34507/queries-4096` | 30 | 128461.000 | 3825.000 | 89375.500 | 1585.500 | 0.718944 | 0.678473–0.737605 | not-applicable | 0.692857 | 0.992950 (0.986700–1.001005) |
| standard | `bplus/wide-key-value/key-32-bytes/value-32-bytes/remove-random/insert-ascending/34507` | 30 | 2033855.000 | 10460.000 | 2780970.500 | 20985.000 | 1.369299 | 1.363598–1.375962 | not-applicable | 1.371826 | 1.000147 (0.997180–1.007736) |
| standard | `bplus/wide-key-value/key-32-bytes/value-32-bytes/remove-random/insert-random/34507` | 30 | 2057225.500 | 8650.500 | 2690295.000 | 10630.000 | 1.310262 | 1.305544–1.312321 | not-applicable | 1.293462 | 0.998948 (0.996054–1.001485) |
| standard | `bplus/wide-key-value/key-32-bytes/value-32-bytes/remove-sequential/insert-ascending/34507` | 30 | 940702.000 | 9495.000 | 863936.000 | 9349.500 | 0.920884 | 0.908385–0.932237 | not-applicable | 0.863804 | 1.065430 (1.051942–1.090369) |
| standard | `bplus/wide-key-value/key-32-bytes/value-32-bytes/remove-sequential/insert-random/34507` | 30 | 2057090.000 | 10055.500 | 2687845.000 | 10725.000 | 1.307483 | 1.301005–1.311603 | not-applicable | 1.301989 | 0.999815 (0.996159–1.003548) |
| standard | `bplus/working-set/insert/ascending/34507` | 30 | 982987.000 | 11405.500 | 576424.000 | 6025.000 | 0.586406 | 0.582831–0.590403 | not-applicable | 0.587629 | 0.997584 (0.993172–1.003641) |
| standard | `bplus/working-set/insert/random/34507` | 30 | 1816813.500 | 9164.500 | 2018620.000 | 10360.000 | 1.112900 | 1.108600–1.115670 | not-applicable | 1.109134 | 1.003263 (1.000234–1.005004) |
| standard | `bplus/working-set/insert/reverse/34507` | 30 | 615805.000 | 4715.500 | 470884.000 | 3615.000 | 0.765785 | 0.759927–0.771773 | not-applicable | 0.778827 | 0.999315 (0.980498–1.005864) |
| standard | `bplus/working-set/lookup-hit/random/items-34507/queries-4096` | 30 | 163596.000 | 3150.000 | 143306.000 | 8910.000 | 0.853917 | 0.826184–0.924831 | not-applicable | 0.891405 | 1.010781 (1.005537–1.017823) |
| standard | `bplus/working-set/lookup-hit/sequential/items-34507/queries-4096` | 30 | 116961.000 | 1800.500 | 87800.500 | 2825.000 | 0.752440 | 0.714871–0.764501 | not-applicable | 0.729551 | 1.019521 (1.010359–1.029294) |
| standard | `bplus/working-set/lookup-hit/skewed-hot/items-34507/queries-4096` | 30 | 91296.000 | 1880.500 | 77725.500 | 5694.500 | 0.853967 | 0.785016–0.887220 | not-applicable | 0.839336 | 1.013062 (1.008737–1.017224) |
| standard | `bplus/working-set/lookup-miss/sequential/items-34507/queries-4096` | 30 | 118581.000 | 2030.000 | 79940.500 | 525.500 | 0.675044 | 0.670494–0.680422 | not-applicable | 0.672624 | 1.007356 (1.004944–1.009979) |
| standard | `bplus/working-set/remove-random/34507` | 30 | 2050856.000 | 9751.000 | 2136791.000 | 10485.500 | 1.041041 | 1.036636–1.044623 | not-applicable | 1.040645 | 0.998981 (0.995861–1.002111) |
| standard | `bplus/working-set/remove-sequential/34507` | 30 | 463103.000 | 5465.500 | 447073.500 | 6079.500 | 0.964800 | 0.957863–0.973376 | not-applicable | 0.957332 | 1.008371 (1.000102–1.017468) |

复现：`python3 scripts/bench-tree.py --tree bplus --baseline-commit caba6324762eb297874ad72280f5c6de0caa9f5b --working-set small --part all --seed 0x4a6f792120261209`。

## 6. 参考

- [RFC 0003：Collections，尤其 §6.5](../rfcs/RFC-0003-collections.md)
- [现有集合性能计划](collections-performance.md)
- [RFC 0000：allocx](../rfcs/RFC-0000-allocx.md)
