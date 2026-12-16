# tree-v1：经典 B-tree 和 B+ 的同轨测试协议

本目录仅供仓库内测量，不随 crate 发布。运行环境、样本顺序、时钟、控制组、校验与 CSV 见 [公共协议](../../../docs/benchmarks/README.md)。例如，先在仓库外创建一个新的父目录：

```sh
out=$(mktemp -d)
for variant in timing audit; do
    python3 scripts/bench.py run -p allocx-btree --bench btree_ops \
        --variant "$variant" --part all --size smoke --out "$out/$variant" &&
    python3 scripts/bench.py verify --input "$out/$variant" || exit 1
done
```

## 实现和复用边界

- `crates/allocx-btree/benches/btree_ops.rs` 是经典 B-tree 的入口。它给出泛型类型别名 `Map<K,V,A>`、`Set<K,A>`，插入结果 `InsertOutcome`、`SetInsertOutcome`，以及仅在 `diagnostics` 下的 `Shape`。入口调用 `trees::Suite::run(env!("CARGO_PKG_NAME"), "btree_ops")`。
- `trees.rs`、`trees/{backend,cases,trace,meter,audit}.rs` 构成一套独立于包名的源码。这些文件固定放在公共辅助包的 bench-only 目录，两边入口使用相对 `#[path]` 引用同一个 `trees.rs`，无需让生产库相互依赖。代码在拥有入口的包下编译，所以 `cfg(feature="diagnostics")` 对应被测包而非 helper。B+ 入口提供自己的同名导入（含 `BPlusTreeStructure as Shape`），包和 target 名不同。额外探针或 PMU 不计入以下矩阵。
- `trees/backend.rs` 是静态分派的接口适配层；只读和可变查询、按序迭代、闭区间、插入与替换的旧值、删除和弹出均在此统一语义。不用动态派发，不把 `std::collect` 当作逐项插入的对照。双方均按给定顺序逐项建树。
- 清单中的 `policy = "tree-v1"` 是矩阵版本。接入第二棵树时应**共用**该矩阵，按包替换目标名，不再发明另一套 case ID。对齐时按 `case_id,seed,lane` 连接 `plan.csv`，要求 `items,setup,allocator,comparator,unit,units_per_iter,trace_digest,expected_digest` 全等，再检查控制组和样本数。两次独立执行能比较同一工作负载，不能冒充两树在同一进程内的 AX 配对样本。AX 始终是本包相对 std。

## 计时矩阵（无默认 feature，不开启 diagnostics 和 panic-api）

稳定键为 `tree.v1.<组名>.<建树顺序>.<动作>[.<查找接口>]`；例如 `tree.v1.layout-map-k4-v32.random.hit-random.get-value`。确切 ID 由 Cargo 清单声明，入口从下列组合独立枚举，runner 在计时前检查集合。N 和 seed 作为单独的列，不拼到 ID 里。

| part | 组 | 每组内容 | 合计 |
| --- | --- | --- | ---: |
| standard | standard-map / standard-set | 插入升序、降序、乱序；乱序建树后查三种命中和顺序未命中，顺序/随机删除 | 18 |
| standard | wide-map / costly-ord-map | 各以升序、乱序分别建树；每种顺序含插入、四种点查、两种删除 | 28 |
| standard | api-map / api-set | 迭代、首尾交错、正反 nth、闭范围命中/外侧空范围/正反 nth、从首尾弹出；Map 另有 get_mut、clone、clear | 23 |
| layout | layout-map-k{4,32}-v{4,32} | 逐项插入、随机删、随机换；三种命中各测 contains-key / get / get-value，随机未命中测 contains-key / get | 56 |
| layout | layout-set-k{4,32} | 插入、随机删、重复插入、三种命中和随机未命中 | 14 |

`--part all` 是 69 + 70 = 139 项。命中按顺序、随机、热点分开。Map 的 get 对返回的引用选项做 black_box，get-value 实际读取值；Set 的 update 是重复插入，不是删除再插入。计时单位分四种：

- `query`：点查，每轨固定 4,096 次，不以 N 为分母。
- `call`：迭代器正/反 nth、闭范围正/反 nth 及右侧空区间。每次新建迭代器，取第 `len / 2` 个（从 0 起）；范围含两端，秩为 `N/4..=3N/4`（整数下取整），空区间位于最大键右侧。
- `entry`：整次扫描、clone、clear 以 N 计；范围遍历只按实际命中条目数计。
- `operation`：其余每次 N 个操作。插入从空树开始，其余从同轨建好的树开始；pop 测到树空，不额外计失败的 pop。

准备输入、重建、计时后的析构与全量校验不计时；操作自身的分配或释放在计时内。只读同侧复用夹具，一批一个时钟区间；可变操作各次重建，单独累加计时；clone 的结果留至计时后再销毁。预检比对 std 与候选的操作摘要，另按秩检查有序键值、长度、清空、更新、复制结果。计时中保留可观测输出并检查每批摘要，不能用事后遍历时间代替操作成本。

## 九族规模与输入

标准 Map/Set 使用 u32；API 复用对应标准族。昂贵 Ord 是 4 字节数值序，比较时执行四次不可消去的 SplitMix64 混合，值 32 字节。布局 Map 按键值各 4/32 字节取四种组合，Set 按键取两种；wide 复用 k32-v32。32 字节类型为 `[u32;8]`。同一族的 N 在每个实现、操作、建树顺序和轨道间固定。

- smoke 256、small 32,768；`--items` 指定 custom，范围 32 至 1,073,741,823。单线程、单核，不收私有参数。seed、预热与每批下限由公共入口统一指定。
- full 取 `max(256, ceil((4 × LLC + 4096)/P))`，P 为实际 K 和 V 的字节数之和，Set 的 V 为零字节。这两种实现和 std 均逐项保存未压缩的独立对象；即便扣去 4 KiB 句柄可内联空间，余下有效载荷也不少于 4 × LLC。预检拒绝超长句柄、溢出和低于 `N × (8P + 384) + 4 MiB` 的内存预算。该预算覆盖输入、两侧夹具、clone 与节点余量，不等于 OS 的可分配保证。
- full 计时不安装计数器。配套 full audit 还必须**实测**每一族、每种建树方式两边的存活请求均不少于四倍 LLC。只看估算、仅计时、子集、smoke、small 或 custom 都不能替代这项实测。筛选结果与待裁决的历史验收口径见[控制、筛选和正式判据](../../../docs/benchmarks/README.md#benchmark-policy)。

秩 i 的键为 2i，值为 i+1，替换为 i+2，宽字重复相同字。插入用原始/反向/以 `seed XOR 0x726f6f74` 驱动的 Fisher–Yates 顺序；操作序列用独立流 `seed XOR 0x70726f62`。点查划分等秩层，每层取一点；N 较小时允许重复。随机查询打乱同一序列。热点查询含 410 个全域分层点，其余从前 1/16 取样后共同打乱。miss 在 N−1 个内部间隙取奇数，不向区间外集中。精确混合、取样与摘要算法以 `trees/trace.rs` 为准。

## 审计矩阵（仅 diagnostics，part all）

九族各用顺序和乱序建树；两标准族额外覆盖逆序。每个 seed 共 20 条轨迹 × 3 路。拒绝注入与计数器均只在 audit 编译，不污染计时：

1. **space**：双方在相同 System 域逐项建树。报告建好时存活请求字节与块数、峰值请求字节、申请次数，以及 drop 后余额；任一余额非零即失败。不包括输入向量、CSV、分配器内部空闲量或 RSS。
2. **structure**：候选树通过公开诊断接口给出节点、叶、树高、条目、叶容量及占用边界、内部子边和容量，并校验节点和边数。std 不提供内部节点信息，不伪造零值。
3. **failure**：候选树分别在初次申请、已有元素后的下一次节点申请拒绝（每种一次）。验证退回输入一致、成功前缀完整、失败前后存活字节与块数相同、销毁后余额为零。它只覆盖上述两个边界，不是穷举每一个失败点。
