# B+ 树基准

遵循[统一运行协议](../../../docs/benchmarks/README.md)与 [tree-v1](../../allocx-bench/benches/TREE_PROTOCOL.md)。在仓库根目录指定**仓库以外**的结果路径，每个子目录只创建一次。例如：

```sh
out=$(mktemp -d)
run() {
    python3 scripts/bench.py run -p allocx-btree --bench "$1" --variant "$2" \
        --part all --size smoke --out "$out/$2" &&
    python3 scripts/bench.py verify --input "$out/$2"
}
run bplus_ops timing &&
run bplus_ops audit &&
run bplus_probes probes &&
run bplus_pmu pmu
```

## 两树共用的主矩阵

- `bplus_ops:timing`：无默认特性，69 项 standard、70 项 layout，按相同顺序与 std 逐项建树。与同包的 `btree_ops:timing`（显式 Classic）共用适配器、轨迹、规模、单位与校验。两个二进制分别相对 std 计时，不能冒充 B+ 对 Classic 的一组 AX 配对。
- `bplus_ops:audit`：仅开启 `diagnostics`，20 种建树轨迹分别验证 space、structure、failure。单独报告存活请求与释放、叶占用和子边，以及拒绝后的输入返还与内容保持。
- 横向核验两个目标的 `plan.csv`：按 `case_id,seed,lane` 一对一连接，比较 `items,setup,allocator,comparator,unit,units_per_iter,trace_digest,expected_digest`。对比前还要检查运行环境、样本完整性和控制组。以下两项额外实验**不参与 139 项计时判定**。

## B+ 独立探针

`bplus_probes:probes` 关闭仪表，使用 `u32 → [u32; 8]`。按序槽位批建后，逐项核对 K/V、按秩连续的 64 个 key 地址以及每个 `get` 返回的引用与迭代器对应引用同址。只有实测连续段与当前布局匹配才开始测量，不推断相邻叶的物理位置。smoke 取 256，small 取 32,768；自定义 N 要求为 64 的倍数且至少有两叶，不定义 full。仅报绝对值，不用 std 的不同叶布局充当对照。

| 组 | 操作与分母 |
| --- | --- |
| separator | 各非首叶首键、该键的有序前驱、二者间的不存在键，分别走 `contains_key`，每轮各 `N/64 - 1` 次查询。 |
| range | 逐分界点取 16 项闭区间，比较右叶内部与左右叶各八项；访问键与首个值字，按实际条目数归一。 |
| payload | 按相同种子打乱的 N 个键，比较仅消费 `Option<&V>` 和读取首个 32 位值字，按查询数归一。 |

## 按查询轨迹读取 PMU

`bplus_pmu:pmu` 不开启诊断或 `panic-api`。复用 tree-v1 的案例、冷热查询序列和实际执行闭包，筛出 52 个 layout 和 24 个 standard 点查。主键除 lane 外与计时计划对应，每格独立输出 std 和 B+ 的 cycles、instructions、L1D load misses、LLC load misses、branch misses。Map 的 `contains_key`、`get` 和读取值分开，不把未命中当作值读取。

Linux GNU/musl x86_64 little-endian LP64 上用 `perf_event_open` 只观察当前绑定线程的用户态。每侧预先建树并完整热跑一轮，随后每个事件新开一个计数器，只包住一次 4,096 查询的执行闭包。包含该闭包的一次批次读钟、摘要计算与开关边界的用户态开销，不含构建、销毁、预热、结果核验与 CSV 写入。事件分别重跑相同轨迹，不是同时采样。原始读数保存在 `metrics.csv`，可除以计划里的查询数，不按容器元素数分摊，也不相加构造跨工作负载的硬件总数。

硬件能力不足、权限拒绝、未实现平台、计数器调度时间不足等情况保留原因，值为空、状态为 `unsupported`；不会缩放部分读数或以零填补。意外读写错误直接使运行失败。smoke 只能验证协议与执行路径，不能作性能判断。
