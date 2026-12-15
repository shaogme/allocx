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

Candidate source fingerprint `3584b306f08473473ca2d86fe49fe9577aa54f76789deb99aebf824d49b8f1e3`；baseline source fingerprint `3584b306f08473473ca2d86fe49fe9577aa54f76789deb99aebf824d49b8f1e3`；benchmark fingerprint `2207568945fc8068350c320309cfd909853f7180aedc1c3d9e5ac9335b8a240d`；measurement fingerprint `0753b8fb07742c7710d195952e77c25ac6c0a66dfd0a607ffee67f9a05fe2293`。基线提交：`b396df9af0c0bf1266e7926c9901beeea604e303`。原始日志、预检 profile、冻结 workload plan 和 JSON 摘要保存在 `/tmp/allocx-tree-20261215T081104Z`。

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
| standard | `bplus-api/map/clear/34507` | 30 | 233060.500 | 710.000 | 9985.000 | 99.000 | 0.042728 | 0.042319–0.042946 | not-applicable | 0.043736 | 0.978161 (0.968307–1.000443) |
| standard | `bplus-api/map/clone/34507` | 30 | 55834.000 | 325.000 | 39842.000 | 550.000 | 0.711069 | 0.705228–0.719381 | not-applicable | 0.705305 | 1.007217 (0.999209–1.016011) |
| standard | `bplus-api/map/get-mut/34507` | 30 | 692446.000 | 3825.500 | 600209.500 | 2341.500 | 0.870499 | 0.866542–0.877281 | not-applicable | 0.868950 | 1.002857 (0.999461–1.005875) |
| standard | `bplus-api/map/iterate-interleaved-ends/34507` | 30 | 37408.000 | 130.000 | 24496.500 | 90.000 | 0.652915 | 0.652065–0.655903 | not-applicable | 0.651421 | 1.003483 (0.999592–1.004106) |
| standard | `bplus-api/map/iterate-nth-back/34507` | 30 | 18142.875 | 76.312 | 1238.188 | 9.438 | 0.068302 | 0.067740–0.068524 | not-applicable | 0.068395 | 0.999952 (0.985353–1.006706) |
| standard | `bplus-api/map/iterate-nth/34507` | 30 | 10294.700 | 60.900 | 1981.200 | 11.900 | 0.192321 | 0.190783–0.193442 | not-applicable | 0.200791 | 0.948452 (0.943162–0.978173) |
| standard | `bplus-api/map/iterate/34507` | 30 | 20586.500 | 74.500 | 18701.500 | 105.500 | 0.907372 | 0.905011–0.911130 | not-applicable | 0.907859 | 1.004307 (0.993034–1.010158) |
| standard | `bplus-api/map/pop-first/34507` | 30 | 527130.000 | 4024.500 | 269398.000 | 6195.000 | 0.509432 | 0.501107–0.518073 | not-applicable | 0.507326 | 0.997169 (0.967995–1.022857) |
| standard | `bplus-api/map/pop-last/34507` | 30 | 541210.500 | 4195.500 | 137294.000 | 820.000 | 0.254365 | 0.252914–0.257971 | not-applicable | 0.258385 | 0.993095 (0.979141–1.003877) |
| standard | `bplus-api/map/range-hit/34507` | 30 | 13048.500 | 20.000 | 8195.750 | 74.500 | 0.627515 | 0.625216–0.631186 | not-applicable | 0.627723 | 0.996628 (0.980110–1.005581) |
| standard | `bplus-api/map/range-miss/34507` | 30 | 32.017 | 1.739 | 29.430 | 0.516 | 0.899188 | 0.769496–0.946751 | not-applicable | 0.729029 | 1.021180 (1.004488–1.041296) |
| standard | `bplus-api/map/range-nth-back/34507` | 30 | 6973.846 | 45.290 | 704.231 | 4.185 | 0.100966 | 0.099989–0.101296 | not-applicable | 0.104117 | 0.984046 (0.945475–0.991514) |
| standard | `bplus-api/map/range-nth/34507` | 30 | 9743.683 | 50.250 | 885.000 | 8.166 | 0.091186 | 0.090390–0.094128 | not-applicable | 0.088133 | 1.040222 (1.019799–1.056657) |
| standard | `bplus-api/set/iterate-interleaved-ends/34507` | 30 | 34492.000 | 30.500 | 21341.000 | 25.000 | 0.618723 | 0.618117–0.619315 | not-applicable | 0.617316 | 1.000911 (1.000211–1.001664) |
| standard | `bplus-api/set/iterate-nth-back/34507` | 30 | 17995.111 | 338.389 | 1146.167 | 11.167 | 0.063938 | 0.063810–0.067408 | not-applicable | 0.061920 | 1.018570 (1.000355–1.033000) |
| standard | `bplus-api/set/iterate-nth/34507` | 30 | 15327.191 | 101.072 | 1572.500 | 24.762 | 0.102592 | 0.100706–0.104104 | not-applicable | 0.099121 | 0.999515 (0.988653–1.037140) |
| standard | `bplus-api/set/iterate/34507` | 30 | 25192.000 | 86.000 | 18706.500 | 45.500 | 0.743945 | 0.741646–0.746846 | not-applicable | 0.740951 | 1.001850 (1.000001–1.003765) |
| standard | `bplus-api/set/pop-first/34507` | 30 | 393300.500 | 4245.500 | 253316.500 | 8114.500 | 0.641163 | 0.635224–0.661960 | not-applicable | 0.706342 | 0.905171 (0.784816–0.955751) |
| standard | `bplus-api/set/pop-last/34507` | 30 | 404071.500 | 3485.500 | 140194.500 | 694.500 | 0.347963 | 0.346625–0.351210 | not-applicable | 0.344437 | 0.994864 (0.973905–0.998534) |
| standard | `bplus-api/set/range-hit/34507` | 30 | 9980.000 | 54.500 | 6493.250 | 25.500 | 0.651547 | 0.650160–0.652456 | not-applicable | 0.652233 | 1.001200 (0.999270–1.002741) |
| standard | `bplus-api/set/range-miss/34507` | 30 | 29.604 | 0.519 | 28.564 | 0.623 | 0.967849 | 0.950276–0.972801 | not-applicable | 0.972337 | 1.001267 (0.971981–1.017234) |
| standard | `bplus-api/set/range-nth-back/34507` | 30 | 9255.169 | 38.577 | 652.034 | 5.562 | 0.070430 | 0.069625–0.070727 | not-applicable | 0.071049 | 1.002049 (0.952163–1.012192) |
| standard | `bplus-api/set/range-nth/34507` | 30 | 7905.586 | 27.991 | 748.417 | 27.391 | 0.094565 | 0.088477–0.095789 | not-applicable | 0.091733 | 0.980212 (0.955053–1.007305) |
| standard | `bplus-set/working-set/insert/ascending/34507` | 30 | 969303.500 | 7365.000 | 550146.500 | 2745.000 | 0.565610 | 0.563985–0.569642 | not-applicable | 0.563947 | 1.000700 (0.999257–1.005353) |
| standard | `bplus-set/working-set/insert/random/34507` | 30 | 1692655.000 | 4413.000 | 1937792.500 | 8153.500 | 1.144079 | 1.138711–1.146996 | not-applicable | 1.143496 | 0.999857 (0.993079–1.003699) |
| standard | `bplus-set/working-set/insert/reverse/34507` | 30 | 600124.000 | 7175.500 | 451484.500 | 8230.500 | 0.758147 | 0.743168–0.774365 | not-applicable | 0.764304 | 0.976568 (0.918578–1.006575) |
| standard | `bplus-set/working-set/lookup-hit/random/items-34507/queries-4096` | 30 | 155785.500 | 1350.500 | 137979.000 | 6425.500 | 0.887944 | 0.846930–0.925843 | not-applicable | 0.872740 | 0.994279 (0.988413–0.997348) |
| standard | `bplus-set/working-set/lookup-hit/sequential/items-34507/queries-4096` | 30 | 113663.000 | 1544.500 | 80380.500 | 2205.000 | 0.700440 | 0.678742–0.726033 | not-applicable | 0.719584 | 0.995309 (0.989901–0.997643) |
| standard | `bplus-set/working-set/lookup-hit/skewed-hot/items-34507/queries-4096` | 30 | 91451.000 | 2285.000 | 75975.500 | 5995.500 | 0.835884 | 0.763698–0.856255 | not-applicable | 0.791849 | 1.021085 (1.003816–1.033577) |
| standard | `bplus-set/working-set/lookup-miss/sequential/items-34507/queries-4096` | 30 | 114607.500 | 780.500 | 86241.000 | 2025.500 | 0.751907 | 0.722167–0.760481 | not-applicable | 0.739475 | 1.003741 (0.995171–1.007047) |
| standard | `bplus-set/working-set/remove-random/34507` | 30 | 1625973.000 | 7669.500 | 1971915.500 | 7975.500 | 1.212096 | 1.207104–1.215591 | not-applicable | 1.214878 | 0.996011 (0.977486–1.001791) |
| standard | `bplus-set/working-set/remove-sequential/34507` | 30 | 414822.500 | 6631.000 | 384205.000 | 7630.500 | 0.929035 | 0.917368–0.944561 | not-applicable | 0.920134 | 0.999282 (0.816817–1.008568) |
| standard | `bplus/costly-ord/key-4-bytes/value-32-bytes/insert-ascending/34507` | 30 | 6599201.500 | 15864.500 | 2861040.000 | 12242.000 | 0.432974 | 0.432284–0.434775 | not-applicable | 0.432543 | 1.000400 (0.997488–1.003294) |
| standard | `bplus/costly-ord/key-4-bytes/value-32-bytes/insert-random/34507` | 30 | 4942943.000 | 5119.500 | 3574517.500 | 7309.000 | 0.723449 | 0.722368–0.724686 | not-applicable | 0.722654 | 1.000425 (0.998307–1.003234) |
| standard | `bplus/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/random/insert-ascending/items-34507/queries-4096` | 30 | 567917.500 | 4745.000 | 435739.000 | 3105.000 | 0.764475 | 0.760017–0.776725 | not-applicable | 0.764052 | 1.003724 (1.000266–1.006290) |
| standard | `bplus/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/random/insert-random/items-34507/queries-4096` | 30 | 567192.500 | 3150.000 | 409847.000 | 3885.500 | 0.718351 | 0.714177–0.729512 | not-applicable | 0.719995 | 1.002406 (0.999282–1.006748) |
| standard | `bplus/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/sequential/insert-ascending/items-34507/queries-4096` | 30 | 526424.500 | 4225.000 | 373165.000 | 2540.000 | 0.705855 | 0.701553–0.714748 | not-applicable | 0.704206 | 1.001404 (0.999568–1.002595) |
| standard | `bplus/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/sequential/insert-random/items-34507/queries-4096` | 30 | 527134.500 | 4125.500 | 347037.500 | 1935.500 | 0.654718 | 0.652605–0.661635 | not-applicable | 0.654379 | 0.998451 (0.996100–0.999669) |
| standard | `bplus/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/skewed-hot/insert-ascending/items-34507/queries-4096` | 30 | 343133.000 | 2445.000 | 282914.000 | 1175.500 | 0.824139 | 0.822204–0.830609 | not-applicable | 0.828951 | 0.999223 (0.995232–1.001802) |
| standard | `bplus/costly-ord/key-4-bytes/value-32-bytes/lookup-hit/skewed-hot/insert-random/items-34507/queries-4096` | 30 | 341802.000 | 1520.000 | 352723.000 | 535.500 | 1.032467 | 1.028509–1.034902 | not-applicable | 1.031779 | 0.996388 (0.991636–1.000694) |
| standard | `bplus/costly-ord/key-4-bytes/value-32-bytes/lookup-miss/ascending/items-34507/queries-4096` | 30 | 545321.500 | 3580.000 | 388426.000 | 2509.500 | 0.712459 | 0.706578–0.716698 | not-applicable | 0.706318 | 1.001465 (1.000295–1.002942) |
| standard | `bplus/costly-ord/key-4-bytes/value-32-bytes/lookup-miss/random/items-34507/queries-4096` | 30 | 546290.500 | 3785.000 | 361399.000 | 1905.500 | 0.661029 | 0.655448–0.666714 | not-applicable | 0.659225 | 0.997076 (0.993944–0.998413) |
| standard | `bplus/costly-ord/key-4-bytes/value-32-bytes/remove-random/insert-ascending/34507` | 30 | 4950389.500 | 9087.000 | 3633663.000 | 12371.000 | 0.734485 | 0.733161–0.737377 | not-applicable | 0.733716 | 0.999256 (0.997525–1.001628) |
| standard | `bplus/costly-ord/key-4-bytes/value-32-bytes/remove-random/insert-random/34507` | 30 | 4954719.500 | 14635.000 | 3585875.000 | 8268.500 | 0.723595 | 0.721822–0.725064 | not-applicable | 0.722297 | 1.002605 (1.000471–1.003910) |
| standard | `bplus/costly-ord/key-4-bytes/value-32-bytes/remove-sequential/insert-ascending/34507` | 30 | 1612136.000 | 15046.000 | 1514475.000 | 10240.000 | 0.937442 | 0.932123–0.947399 | not-applicable | 0.958396 | 0.989604 (0.986919–1.000446) |
| standard | `bplus/costly-ord/key-4-bytes/value-32-bytes/remove-sequential/insert-random/34507` | 30 | 4966091.000 | 14201.000 | 3595608.500 | 17301.500 | 0.722836 | 0.719745–0.726600 | not-applicable | 0.720781 | 1.005590 (1.002193–1.007176) |
| layout | `bplus/layout/map/key-32-bytes/value-32-bytes/working-set/34507/insert/random` | 30 | 22112.000 | 900.500 | 18776.500 | 1089.500 | 0.856183 | 0.845734–0.865946 | not-applicable | 0.874335 | 1.000527 (0.995209–1.011481) |
| layout | `bplus/layout/map/key-32-bytes/value-32-bytes/working-set/34507/lookup-hit/random/contains-key` | 30 | 182357.000 | 2110.000 | 232970.500 | 11926.000 | 1.249905 | 1.195290–1.326089 | not-applicable | 1.281113 | 1.003060 (0.998801–1.009318) |
| layout | `bplus/layout/map/key-32-bytes/value-32-bytes/working-set/34507/lookup-hit/random/get` | 30 | 173676.500 | 3939.500 | 237215.000 | 9636.000 | 1.353973 | 1.291152–1.406134 | not-applicable | 1.341005 | 0.999856 (0.995075–1.005201) |
| layout | `bplus/layout/map/key-32-bytes/value-32-bytes/working-set/34507/lookup-hit/random/get-value` | 30 | 175227.000 | 1641.000 | 245371.500 | 8600.000 | 1.401112 | 1.330801–1.445997 | not-applicable | 1.380432 | 1.005629 (1.003346–1.009585) |
| layout | `bplus/layout/map/key-32-bytes/value-32-bytes/working-set/34507/lookup-hit/sequential/contains-key` | 30 | 114798.000 | 1935.500 | 112697.000 | 2024.500 | 0.982393 | 0.968013–1.001842 | not-applicable | 0.966765 | 1.016701 (1.002267–1.031083) |
| layout | `bplus/layout/map/key-32-bytes/value-32-bytes/working-set/34507/lookup-hit/sequential/get` | 30 | 106007.000 | 1430.000 | 112062.500 | 1435.000 | 1.065012 | 1.050814–1.078546 | not-applicable | 1.048683 | 1.001472 (0.994714–1.005661) |
| layout | `bplus/layout/map/key-32-bytes/value-32-bytes/working-set/34507/lookup-hit/sequential/get-value` | 30 | 107497.000 | 1225.000 | 120983.000 | 795.000 | 1.128290 | 1.109056–1.141695 | not-applicable | 1.129145 | 0.994998 (0.989315–0.998307) |
| layout | `bplus/layout/map/key-32-bytes/value-32-bytes/working-set/34507/lookup-hit/skewed-hot/contains-key` | 30 | 89441.000 | 1585.000 | 104681.500 | 2710.500 | 1.164587 | 1.125827–1.184585 | not-applicable | 1.170574 | 1.002911 (0.999242–1.006702) |
| layout | `bplus/layout/map/key-32-bytes/value-32-bytes/working-set/34507/lookup-hit/skewed-hot/get` | 30 | 86491.000 | 2840.000 | 107381.500 | 4230.000 | 1.226709 | 1.190707–1.269072 | not-applicable | 1.229972 | 1.001366 (0.985105–1.010558) |
| layout | `bplus/layout/map/key-32-bytes/value-32-bytes/working-set/34507/lookup-hit/skewed-hot/get-value` | 30 | 88090.500 | 3845.500 | 111952.500 | 5155.500 | 1.219822 | 1.197847–1.303261 | not-applicable | 1.240256 | 1.003319 (0.994084–1.017201) |
| layout | `bplus/layout/map/key-32-bytes/value-32-bytes/working-set/34507/lookup-miss/random/contains-key` | 30 | 194507.500 | 2415.500 | 195273.000 | 8511.000 | 0.999494 | 0.954000–1.036194 | not-applicable | 0.966576 | 0.995964 (0.993093–0.999185) |
| layout | `bplus/layout/map/key-32-bytes/value-32-bytes/working-set/34507/lookup-miss/random/get` | 30 | 186722.000 | 3585.000 | 195708.000 | 8150.500 | 1.019270 | 0.992795–1.091358 | not-applicable | 1.049096 | 1.003572 (0.999621–1.006109) |
| layout | `bplus/layout/map/key-32-bytes/value-32-bytes/working-set/34507/remove/random` | 30 | 29857.000 | 1785.000 | 26911.500 | 3970.500 | 0.889837 | 0.723615–1.039386 | not-applicable | 0.960101 | 0.997362 (0.989503–1.002830) |
| layout | `bplus/layout/map/key-32-bytes/value-32-bytes/working-set/34507/update/random` | 30 | 54833.000 | 2780.500 | 61264.000 | 3865.500 | 1.138228 | 1.022688–1.224466 | not-applicable | 1.166874 | 0.997249 (0.989254–1.001398) |
| layout | `bplus/layout/map/key-32-bytes/value-4-bytes/working-set/34507/insert/random` | 30 | 20931.500 | 1135.500 | 18526.000 | 930.000 | 0.898781 | 0.863850–0.921918 | not-applicable | 0.886729 | 0.991258 (0.980478–1.013192) |
| layout | `bplus/layout/map/key-32-bytes/value-4-bytes/working-set/34507/lookup-hit/random/contains-key` | 30 | 160130.500 | 3115.000 | 226210.000 | 9531.000 | 1.425363 | 1.340920–1.496766 | not-applicable | 1.381105 | 1.012719 (1.005218–1.022274) |
| layout | `bplus/layout/map/key-32-bytes/value-4-bytes/working-set/34507/lookup-hit/random/get` | 30 | 174382.000 | 3050.000 | 234521.000 | 11291.000 | 1.372208 | 1.270803–1.399992 | not-applicable | 1.281781 | 1.015851 (1.005951–1.022520) |
| layout | `bplus/layout/map/key-32-bytes/value-4-bytes/working-set/34507/lookup-hit/random/get-value` | 30 | 159560.000 | 3356.000 | 239281.000 | 11456.000 | 1.446799 | 1.404504–1.547861 | not-applicable | 1.493272 | 1.001652 (0.995335–1.011442) |
| layout | `bplus/layout/map/key-32-bytes/value-4-bytes/working-set/34507/lookup-hit/sequential/contains-key` | 30 | 98247.000 | 2075.000 | 113647.000 | 1680.000 | 1.144682 | 1.121988–1.174949 | not-applicable | 1.137009 | 1.007084 (0.995967–1.014665) |
| layout | `bplus/layout/map/key-32-bytes/value-4-bytes/working-set/34507/lookup-hit/sequential/get` | 30 | 111982.500 | 825.000 | 112862.500 | 1069.500 | 1.006956 | 0.999344–1.015947 | not-applicable | 0.988042 | 1.015600 (1.003878–1.020988) |
| layout | `bplus/layout/map/key-32-bytes/value-4-bytes/working-set/34507/lookup-hit/sequential/get-value` | 30 | 97696.500 | 2435.000 | 114772.000 | 1105.500 | 1.175560 | 1.135371–1.191651 | not-applicable | 1.155649 | 1.006037 (0.997022–1.021243) |
| layout | `bplus/layout/map/key-32-bytes/value-4-bytes/working-set/34507/lookup-hit/skewed-hot/contains-key` | 30 | 80815.000 | 2230.000 | 102922.000 | 2440.500 | 1.260540 | 1.247209–1.294192 | not-applicable | 1.263473 | 1.007450 (1.000806–1.016071) |
| layout | `bplus/layout/map/key-32-bytes/value-4-bytes/working-set/34507/lookup-hit/skewed-hot/get` | 30 | 87120.500 | 1230.000 | 106287.000 | 4605.000 | 1.208278 | 1.168558–1.244172 | not-applicable | 1.149745 | 1.020974 (1.018198–1.027979) |
| layout | `bplus/layout/map/key-32-bytes/value-4-bytes/working-set/34507/lookup-hit/skewed-hot/get-value` | 30 | 83051.000 | 2949.500 | 107087.000 | 3436.000 | 1.269326 | 1.254624–1.323691 | not-applicable | 1.275049 | 1.008653 (1.001419–1.020600) |
| layout | `bplus/layout/map/key-32-bytes/value-4-bytes/working-set/34507/lookup-miss/random/contains-key` | 30 | 174241.500 | 3935.000 | 196358.000 | 10805.000 | 1.121986 | 1.043696–1.164785 | not-applicable | 1.110202 | 1.001412 (0.996903–1.008738) |
| layout | `bplus/layout/map/key-32-bytes/value-4-bytes/working-set/34507/lookup-miss/random/get` | 30 | 186047.000 | 4130.500 | 197588.000 | 8196.000 | 1.071033 | 1.003518–1.095747 | not-applicable | 1.024361 | 1.006322 (0.999621–1.014116) |
| layout | `bplus/layout/map/key-32-bytes/value-4-bytes/working-set/34507/remove/random` | 30 | 27962.000 | 1380.000 | 33822.500 | 3750.500 | 1.197499 | 1.106474–1.272958 | not-applicable | 1.181522 | 1.000379 (0.993064–1.017360) |
| layout | `bplus/layout/map/key-32-bytes/value-4-bytes/working-set/34507/update/random` | 30 | 54834.000 | 2645.000 | 63009.000 | 4250.500 | 1.144876 | 1.038317–1.240614 | not-applicable | 1.096697 | 1.008761 (1.003305–1.016644) |
| layout | `bplus/layout/map/key-4-bytes/value-32-bytes/working-set/34507/insert/random` | 30 | 21016.500 | 1595.500 | 17476.000 | 1339.500 | 0.843774 | 0.834562–0.847917 | not-applicable | 0.833969 | 0.995387 (0.990988–1.007167) |
| layout | `bplus/layout/map/key-4-bytes/value-32-bytes/working-set/34507/lookup-hit/random/contains-key` | 30 | 141529.000 | 3315.000 | 141764.000 | 6105.000 | 0.959273 | 0.944026–1.011510 | not-applicable | 0.968348 | 1.006070 (0.995798–1.015974) |
| layout | `bplus/layout/map/key-4-bytes/value-32-bytes/working-set/34507/lookup-hit/random/get` | 30 | 144579.500 | 3785.500 | 144785.000 | 5556.000 | 0.971404 | 0.941314–1.026329 | not-applicable | 0.978141 | 0.996845 (0.994250–1.002301) |
| layout | `bplus/layout/map/key-4-bytes/value-32-bytes/working-set/34507/lookup-hit/random/get-value` | 30 | 153750.000 | 5405.500 | 167056.000 | 10896.000 | 1.019578 | 0.980798–1.153646 | not-applicable | 1.039431 | 0.980041 (0.976434–0.988466) |
| layout | `bplus/layout/map/key-4-bytes/value-32-bytes/working-set/34507/lookup-hit/sequential/contains-key` | 30 | 107372.000 | 3235.000 | 79035.500 | 2585.000 | 0.723889 | 0.704307–0.745875 | not-applicable | 0.710505 | 0.995506 (0.986110–1.009965) |
| layout | `bplus/layout/map/key-4-bytes/value-32-bytes/working-set/34507/lookup-hit/sequential/get` | 30 | 107137.000 | 3630.000 | 85265.500 | 2595.000 | 0.762028 | 0.738727–0.802172 | not-applicable | 0.766351 | 0.996959 (0.990401–1.006499) |
| layout | `bplus/layout/map/key-4-bytes/value-32-bytes/working-set/34507/lookup-hit/sequential/get-value` | 30 | 110102.500 | 4005.000 | 99561.000 | 1900.000 | 0.907049 | 0.888886–0.920025 | not-applicable | 0.917747 | 0.989406 (0.973921–0.998794) |
| layout | `bplus/layout/map/key-4-bytes/value-32-bytes/working-set/34507/lookup-hit/skewed-hot/contains-key` | 30 | 75729.500 | 1835.500 | 71684.500 | 3475.500 | 0.930102 | 0.908150–0.978571 | not-applicable | 0.932392 | 1.009268 (1.001759–1.017980) |
| layout | `bplus/layout/map/key-4-bytes/value-32-bytes/working-set/34507/lookup-hit/skewed-hot/get` | 30 | 76925.000 | 1825.000 | 73365.000 | 3960.000 | 0.922624 | 0.897098–0.968759 | not-applicable | 0.921830 | 1.001857 (0.984791–1.014976) |
| layout | `bplus/layout/map/key-4-bytes/value-32-bytes/working-set/34507/lookup-hit/skewed-hot/get-value` | 30 | 80985.500 | 3195.500 | 79215.000 | 4090.500 | 0.955939 | 0.927020–0.985291 | not-applicable | 0.953395 | 1.011153 (1.008443–1.017548) |
| layout | `bplus/layout/map/key-4-bytes/value-32-bytes/working-set/34507/lookup-miss/random/contains-key` | 30 | 141854.500 | 4004.500 | 118198.000 | 1529.500 | 0.827316 | 0.798632–0.844273 | not-applicable | 0.827231 | 1.002730 (0.997072–1.004142) |
| layout | `bplus/layout/map/key-4-bytes/value-32-bytes/working-set/34507/lookup-miss/random/get` | 30 | 146294.500 | 3525.500 | 116932.500 | 1450.000 | 0.793492 | 0.778257–0.801816 | not-applicable | 0.792726 | 0.997056 (0.992252–1.005041) |
| layout | `bplus/layout/map/key-4-bytes/value-32-bytes/working-set/34507/remove/random` | 30 | 27581.500 | 1709.500 | 26882.000 | 2715.500 | 0.997845 | 0.935537–1.017248 | not-applicable | 1.005741 | 0.985386 (0.977721–0.996768) |
| layout | `bplus/layout/map/key-4-bytes/value-32-bytes/working-set/34507/update/random` | 30 | 46438.000 | 4300.000 | 47548.500 | 1975.500 | 1.010088 | 0.944021–1.164762 | not-applicable | 0.956570 | 0.997061 (0.990412–0.999147) |
| layout | `bplus/layout/map/key-4-bytes/value-4-bytes/working-set/34507/insert/random` | 30 | 19802.000 | 1295.500 | 16241.000 | 1485.000 | 0.835923 | 0.823341–0.842457 | not-applicable | 0.831353 | 1.005404 (0.999515–1.007284) |
| layout | `bplus/layout/map/key-4-bytes/value-4-bytes/working-set/34507/lookup-hit/random/contains-key` | 30 | 136639.000 | 3410.000 | 133164.000 | 5785.000 | 0.945038 | 0.920348–0.997207 | not-applicable | 0.949105 | 1.002566 (0.996693–1.004852) |
| layout | `bplus/layout/map/key-4-bytes/value-4-bytes/working-set/34507/lookup-hit/random/get` | 30 | 138664.000 | 2956.000 | 139859.000 | 6910.500 | 0.977846 | 0.944840–1.028861 | not-applicable | 0.969280 | 0.993100 (0.983752–1.012410) |
| layout | `bplus/layout/map/key-4-bytes/value-4-bytes/working-set/34507/lookup-hit/random/get-value` | 30 | 141889.000 | 4061.000 | 139304.500 | 6035.000 | 0.955070 | 0.919014–1.009205 | not-applicable | 0.950014 | 0.993316 (0.988310–1.004881) |
| layout | `bplus/layout/map/key-4-bytes/value-4-bytes/working-set/34507/lookup-hit/sequential/contains-key` | 30 | 97881.000 | 2980.500 | 79275.500 | 2480.000 | 0.804598 | 0.780270–0.816908 | not-applicable | 0.798842 | 0.999351 (0.991946–1.002102) |
| layout | `bplus/layout/map/key-4-bytes/value-4-bytes/working-set/34507/lookup-hit/sequential/get` | 30 | 99446.500 | 3950.500 | 82505.000 | 1970.500 | 0.822044 | 0.794436–0.832313 | not-applicable | 0.815593 | 0.998819 (0.992673–1.004567) |
| layout | `bplus/layout/map/key-4-bytes/value-4-bytes/working-set/34507/lookup-hit/sequential/get-value` | 30 | 99192.000 | 2520.000 | 80445.500 | 2315.000 | 0.797672 | 0.787663–0.812195 | not-applicable | 0.807521 | 1.004039 (0.973196–1.008023) |
| layout | `bplus/layout/map/key-4-bytes/value-4-bytes/working-set/34507/lookup-hit/skewed-hot/contains-key` | 30 | 75510.000 | 1890.000 | 71259.500 | 4840.000 | 0.908754 | 0.881548–0.957034 | not-applicable | 0.895657 | 1.002342 (1.000706–1.005363) |
| layout | `bplus/layout/map/key-4-bytes/value-4-bytes/working-set/34507/lookup-hit/skewed-hot/get` | 30 | 76710.000 | 2175.500 | 71785.000 | 3025.000 | 0.920356 | 0.884351–0.955735 | not-applicable | 0.908382 | 0.997894 (0.992673–1.005112) |
| layout | `bplus/layout/map/key-4-bytes/value-4-bytes/working-set/34507/lookup-hit/skewed-hot/get-value` | 30 | 77585.000 | 2000.000 | 72745.000 | 3665.500 | 0.923319 | 0.898800–0.956145 | not-applicable | 0.897549 | 1.002280 (0.993054–1.046072) |
| layout | `bplus/layout/map/key-4-bytes/value-4-bytes/working-set/34507/lookup-miss/random/contains-key` | 30 | 138009.000 | 2895.500 | 110858.000 | 1134.000 | 0.801297 | 0.792059–0.815774 | not-applicable | 0.799305 | 1.002402 (0.999543–1.004709) |
| layout | `bplus/layout/map/key-4-bytes/value-4-bytes/working-set/34507/lookup-miss/random/get` | 30 | 139804.000 | 3220.000 | 109172.500 | 1054.500 | 0.778439 | 0.764240–0.794368 | not-applicable | 0.782313 | 1.002067 (0.998001–1.004457) |
| layout | `bplus/layout/map/key-4-bytes/value-4-bytes/working-set/34507/remove/random` | 30 | 25327.000 | 1626.000 | 25126.500 | 2570.500 | 1.015910 | 0.947237–1.036923 | not-applicable | 1.016699 | 0.990673 (0.981473–0.995728) |
| layout | `bplus/layout/map/key-4-bytes/value-4-bytes/working-set/34507/update/random` | 30 | 47438.000 | 1060.000 | 48098.000 | 2460.000 | 0.987452 | 0.974548–1.048763 | not-applicable | 1.020419 | 0.971370 (0.942392–0.992842) |
| layout | `bplus/layout/set/key-32-bytes/working-set/34507/insert/random` | 30 | 17481.000 | 810.000 | 16556.000 | 1280.000 | 0.935853 | 0.909850–0.965963 | not-applicable | 0.941115 | 0.993776 (0.984232–1.008142) |
| layout | `bplus/layout/set/key-32-bytes/working-set/34507/lookup-hit/random` | 30 | 167861.000 | 2040.000 | 226270.000 | 11566.000 | 1.337045 | 1.283336–1.433184 | not-applicable | 1.369101 | 1.002957 (0.997842–1.009359) |
| layout | `bplus/layout/set/key-32-bytes/working-set/34507/lookup-hit/sequential` | 30 | 100331.500 | 1160.500 | 110892.500 | 1585.000 | 1.102613 | 1.083837–1.112782 | not-applicable | 1.119046 | 0.981718 (0.973372–0.987501) |
| layout | `bplus/layout/set/key-32-bytes/working-set/34507/lookup-hit/skewed-hot` | 30 | 90456.000 | 2215.000 | 104727.000 | 3370.000 | 1.165292 | 1.131217–1.184175 | not-applicable | 1.159781 | 1.002852 (0.996941–1.010307) |
| layout | `bplus/layout/set/key-32-bytes/working-set/34507/lookup-miss/random` | 30 | 189248.000 | 2485.500 | 195198.000 | 6961.000 | 1.015320 | 0.976950–1.060878 | not-applicable | 1.016552 | 0.995480 (0.992637–1.000157) |
| layout | `bplus/layout/set/key-32-bytes/working-set/34507/remove/random` | 30 | 25757.000 | 1956.000 | 28496.500 | 6366.000 | 1.097576 | 0.935180–1.254210 | not-applicable | 0.994244 | 1.051382 (1.019508–1.123754) |
| layout | `bplus/layout/set/key-32-bytes/working-set/34507/update/random` | 30 | 47428.000 | 2810.500 | 54859.000 | 3390.000 | 1.146506 | 1.055256–1.303725 | not-applicable | 1.187669 | 1.010722 (1.006913–1.020448) |
| layout | `bplus/layout/set/key-4-bytes/working-set/34507/insert/random` | 30 | 18826.500 | 1490.000 | 16731.000 | 1620.000 | 0.851072 | 0.840069–0.874719 | not-applicable | 0.842631 | 1.004423 (0.992911–1.012569) |
| layout | `bplus/layout/set/key-4-bytes/working-set/34507/lookup-hit/random` | 30 | 156255.500 | 2005.000 | 142464.500 | 1240.000 | 0.908981 | 0.901084–0.924525 | not-applicable | 0.908044 | 1.000779 (0.998067–1.003591) |
| layout | `bplus/layout/set/key-4-bytes/working-set/34507/lookup-hit/sequential` | 30 | 113587.500 | 2805.500 | 81510.500 | 575.500 | 0.721231 | 0.711238–0.734831 | not-applicable | 0.727568 | 1.003956 (0.983575–1.016479) |
| layout | `bplus/layout/set/key-4-bytes/working-set/34507/lookup-hit/skewed-hot` | 30 | 93086.000 | 1925.000 | 82270.500 | 840.500 | 0.885029 | 0.876424–0.890147 | not-applicable | 0.897056 | 0.998815 (0.990079–1.004907) |
| layout | `bplus/layout/set/key-4-bytes/working-set/34507/lookup-miss/random` | 30 | 157580.500 | 2025.500 | 111197.500 | 280.000 | 0.708878 | 0.695682–0.711775 | not-applicable | 0.703603 | 1.004345 (0.999995–1.007976) |
| layout | `bplus/layout/set/key-4-bytes/working-set/34507/remove/random` | 30 | 22611.000 | 1850.500 | 19906.500 | 5355.500 | 0.819351 | 0.704254–0.967580 | not-applicable | 0.714283 | 1.008980 (0.991058–1.038932) |
| layout | `bplus/layout/set/key-4-bytes/working-set/34507/update/random` | 30 | 45083.000 | 520.000 | 45743.000 | 1455.500 | 1.010895 | 0.991372–1.031170 | not-applicable | 1.005115 | 1.000328 (0.996881–1.003459) |
| standard | `bplus/wide-key-value/key-32-bytes/value-32-bytes/insert-ascending/34507` | 30 | 1219566.000 | 31392.500 | 689825.000 | 3120.500 | 0.565694 | 0.556062–0.570267 | not-applicable | 0.566590 | 0.998568 (0.993355–1.005208) |
| standard | `bplus/wide-key-value/key-32-bytes/value-32-bytes/insert-random/34507` | 30 | 2101503.000 | 7618.000 | 2646416.000 | 6946.000 | 1.259186 | 1.253601–1.261041 | not-applicable | 1.252594 | 1.005936 (1.001358–1.007722) |
| standard | `bplus/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/random/insert-ascending/items-34507/queries-4096` | 30 | 173256.000 | 1444.500 | 247886.000 | 9926.000 | 1.421984 | 1.357087–1.466012 | not-applicable | 1.397004 | 0.997238 (0.992067–1.001591) |
| standard | `bplus/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/random/insert-random/items-34507/queries-4096` | 30 | 175656.000 | 1560.500 | 230185.000 | 10205.500 | 1.309384 | 1.256424–1.343688 | not-applicable | 1.365040 | 0.985330 (0.967094–1.005148) |
| standard | `bplus/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/sequential/insert-ascending/items-34507/queries-4096` | 30 | 101711.000 | 1930.000 | 112012.500 | 2405.500 | 1.104861 | 1.072214–1.118042 | not-applicable | 1.099659 | 0.998779 (0.987602–1.007460) |
| standard | `bplus/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/sequential/insert-random/items-34507/queries-4096` | 30 | 101632.000 | 1220.500 | 118747.500 | 2380.000 | 1.169850 | 1.161368–1.179349 | not-applicable | 1.146609 | 1.005096 (0.995116–1.012792) |
| standard | `bplus/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/skewed-hot/insert-ascending/items-34507/queries-4096` | 30 | 89381.000 | 2930.500 | 108692.500 | 4861.000 | 1.199443 | 1.183529–1.256464 | not-applicable | 1.201049 | 1.000265 (0.988515–1.009773) |
| standard | `bplus/wide-key-value/key-32-bytes/value-32-bytes/lookup-hit/skewed-hot/insert-random/items-34507/queries-4096` | 30 | 89171.000 | 2275.500 | 104572.000 | 5515.500 | 1.175763 | 1.119914–1.226416 | not-applicable | 1.163385 | 1.014527 (0.999287–1.034025) |
| standard | `bplus/wide-key-value/key-32-bytes/value-32-bytes/lookup-miss/ascending/items-34507/queries-4096` | 30 | 117313.000 | 2335.500 | 85860.500 | 1345.500 | 0.731586 | 0.714619–0.741937 | not-applicable | 0.728199 | 0.999030 (0.993586–1.005803) |
| standard | `bplus/wide-key-value/key-32-bytes/value-32-bytes/lookup-miss/random/items-34507/queries-4096` | 30 | 119528.000 | 1390.000 | 88391.000 | 925.000 | 0.746509 | 0.742075–0.755821 | not-applicable | 0.744616 | 0.992595 (0.982330–1.003929) |
| standard | `bplus/wide-key-value/key-32-bytes/value-32-bytes/remove-random/insert-ascending/34507` | 30 | 2013763.500 | 9824.000 | 2769357.000 | 11305.500 | 1.375986 | 1.370073–1.384675 | not-applicable | 1.379434 | 1.002950 (0.999369–1.005574) |
| standard | `bplus/wide-key-value/key-32-bytes/value-32-bytes/remove-random/insert-random/34507` | 30 | 2023282.500 | 5890.000 | 2680251.000 | 8220.000 | 1.324628 | 1.321259–1.328618 | not-applicable | 1.317413 | 0.996001 (0.993461–0.998806) |
| standard | `bplus/wide-key-value/key-32-bytes/value-32-bytes/remove-sequential/insert-ascending/34507` | 30 | 927381.000 | 7485.500 | 848210.500 | 4336.000 | 0.913885 | 0.906367–0.919517 | not-applicable | 0.852022 | 1.061978 (1.056600–1.071036) |
| standard | `bplus/wide-key-value/key-32-bytes/value-32-bytes/remove-sequential/insert-random/34507` | 30 | 2025668.000 | 7675.500 | 2693639.000 | 11112.500 | 1.328397 | 1.325097–1.333132 | not-applicable | 1.316604 | 0.998133 (0.996349–1.002965) |
| standard | `bplus/working-set/insert/ascending/34507` | 30 | 1087856.000 | 15496.000 | 572803.000 | 4515.000 | 0.526483 | 0.523732–0.530119 | not-applicable | 0.525941 | 0.998578 (0.992248–1.007744) |
| standard | `bplus/working-set/insert/random/34507` | 30 | 1835810.500 | 11495.500 | 2088417.000 | 7282.500 | 1.136133 | 1.133577–1.142885 | not-applicable | 1.139842 | 0.993902 (0.991888–0.997381) |
| standard | `bplus/working-set/insert/reverse/34507` | 30 | 602069.500 | 4665.500 | 472301.000 | 3885.000 | 0.788026 | 0.784615–0.796438 | not-applicable | 0.810773 | 0.980028 (0.946927–1.000072) |
| standard | `bplus/working-set/lookup-hit/random/items-34507/queries-4096` | 30 | 163921.000 | 3210.000 | 143549.500 | 8030.500 | 0.867749 | 0.819563–0.927444 | not-applicable | 0.851219 | 1.007822 (1.003635–1.010897) |
| standard | `bplus/working-set/lookup-hit/sequential/items-34507/queries-4096` | 30 | 115757.500 | 2230.500 | 89176.000 | 2630.000 | 0.762874 | 0.743489–0.775526 | not-applicable | 0.728630 | 1.023739 (1.010262–1.047702) |
| standard | `bplus/working-set/lookup-hit/skewed-hot/items-34507/queries-4096` | 30 | 90811.000 | 1785.500 | 75140.000 | 5025.000 | 0.821687 | 0.770801–0.865243 | not-applicable | 0.779946 | 1.002027 (0.998844–1.004385) |
| standard | `bplus/working-set/lookup-miss/sequential/items-34507/queries-4096` | 30 | 117982.500 | 2255.500 | 80105.500 | 680.500 | 0.683571 | 0.674602–0.689731 | not-applicable | 0.675377 | 1.018231 (1.011305–1.021357) |
| standard | `bplus/working-set/remove-random/34507` | 30 | 2051273.000 | 10420.500 | 2129884.500 | 10610.500 | 1.039714 | 1.037009–1.042997 | not-applicable | 1.042653 | 0.998867 (0.995751–1.002304) |
| standard | `bplus/working-set/remove-sequential/34507` | 30 | 493888.000 | 7091.000 | 444434.500 | 6305.500 | 0.903756 | 0.893758–0.911515 | not-applicable | 0.837116 | 1.020337 (1.014036–1.033500) |

复现：`python3 scripts/bench-tree.py --tree bplus --baseline-commit b396df9af0c0bf1266e7926c9901beeea604e303 --working-set small --part all --seed 0x4a6f792120261209`。

## 6. 参考

- [RFC 0003：Collections，尤其 §6.5](../rfcs/RFC-0003-collections.md)
- [现有集合性能计划](collections-performance.md)
- [RFC 0000：allocx](../rfcs/RFC-0000-allocx.md)
