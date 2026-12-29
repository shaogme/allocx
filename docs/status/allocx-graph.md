# `allocx-graph`：带世代键的动态多重图

`no_std`、禁止 unsafe、默认 feature 为空；默认正常依赖只含 Core、SlotMap、Vec 与 BitVec。
`allocx::graph` 为可选门面；选择 graph 不打开门面的 slotmap、vec 和 bitvec。开发对照
`petgraph=0.8.3` 不进入生产依赖图。当前不做紧凑无向点对表、不迁移为 CSR、不自动做
Topo/SCC/Dijkstra；不提供跨实例保键 Clone、保键 Serde 或全局图品牌。

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| graph.serde | `Graph::try_snapshot_in / try_snapshot_with / GraphSnapshot::into_scratch / SnapshotScratch / GraphSeed` | feature = "serde" | 显式版本化快照使用本页序号保留方向、自环、平行边及端点角色；不承诺邻接顺序。点、边、临时索引的域都要指定；拒绝可见的多余字段，复用索引先重建。 | present | exported | unspecified | SERDE | COLL-ADAPTER | n/a |
| graph.keys | `DiGraph / UnGraph / Graph / NodeId / EdgeId / DefaultTag` | 基础 | 表内身份，不随无关编辑或缓冲区移动变化；删除换代，异图同标签仍可碰巧匹配。 | present | exported | experimental | SRC,RUN,MIRI | COLL-HANDLE | SAFE-GRAPH |
| graph.storage | `with_allocators / with_tag_and_allocators / node_allocator / edge_allocator / node_storage / edge_storage / try_reserve_nodes_with / try_reserve_edges_with` | 基础 | 空图无申请；每次预留仅变一张表，独立按原请求归还。 | present | exported | experimental | SRC,RUN,MIRI | CORE-RECOVERY,C5 | SAFE-GRAPH |
| graph.edit | `try_add_node / try_link / *_with_policy / unlink / take_isolated_node / remove_node / try_extract_node_into[_with_policy] / try_extract_node_records_into_with_policy / RemovedEdges / RemovedEdgeRecords / RemovedEdge / clear_edges / clear` | 基础 | 拒绝返输入；按 ID 摘边常数步；导出先预留后移动，保留已有前缀，可选择带端点。无输出删点或清空遇析构中断时只会在完整摘链后停下。 | present | exported | experimental | SRC,RUN,MIRI | CORE-RECOVERY,COLL-UNWIND | SAFE-GRAPH |
| graph.panic-edit | `Graph::add_node_or_panic / link_or_panic` | panic-api, 有向 / 无向 | 返回新 NodeId<Tag> / EdgeId<Tag>。节点预留失败转 panic；连边按无效源、无效目的、边预留拒绝分开报告。沿用两套分配端点和既有邻接顺序。 | present | exported | experimental | PAPI-ON,PAPI-RUN | COLL-ADAPTER,CORE-RECOVERY,COLL-UNWIND | SAFE-GRAPH |
| graph.panic-additions-off | `Graph::add_node_or_panic / link_or_panic` | 未启用 panic-api | try_add_node / try_link 仍可取回权重；拆点与带工作区的遍历不改错误协议。 | present | not-exported | experimental | PAPI-OFF | COLL-ADAPTER | SAFE-GRAPH |
| graph.view | `node / edge / endpoints / node_weight_mut / edge_weight_mut / nodes / edges / nodes_mut / edges_mut / EdgeRef / EdgeMut / Edges / incident_edges / edges_between / neighbors / out_edges / in_edges / *_count / undirected_degree` | 按方向选择部分入口 | 唯一关联只产出一次自环；无向度数计两个端点。全表扫描扫历史槽，空洞不是活项。 | present | exported | experimental | SRC,RUN,MIRI | COLL-HANDLE | SAFE-GRAPH |
| graph.walk | `BfsScratch / DfsScratch / SparseBfsScratch / SparseDfsScratch / try_bfs[_many] / try_dfs[_many] / WalkSession` | 对应方向 | 调用方提供两个 scratch 端点；稀疏访问集按活点而非跨度付费。冻结会话可续跑；开始失败不改图，已预留后续步不申请。 | present | exported | experimental | SRC,RUN,MIRI,LINK,TARGET | CORE-RECOVERY,WS-PRODUCTION | SAFE-GRAPH |

## 运行证据

| evidence_id | source | kind | target | command | revision | result |
| --- | --- | --- | --- | --- | --- | --- |
| PAPI-ON | `tests/traits-contract/examples/panic_surface.rs`；`scripts/check-panic-surface.py` | compile | x86_64-unknown-linux-gnu | `python3 scripts/check-panic-surface.py`（仅 graph + panic-api 的独立调用） | 0c1144969db0fb8a5b3da7dbac82a5cf4e50ac64 | pass |
| PAPI-OFF | `tests/traits-contract/examples/panic_surface.rs`；`scripts/check-panic-surface.py` | compile-fail | x86_64-unknown-linux-gnu | `python3 scripts/check-panic-surface.py`（仅 graph，逐调用核对 E0599） | 0c1144969db0fb8a5b3da7dbac82a5cf4e50ac64 | pass |
| PAPI-RUN | `crates/allocx-graph/tests/panic_api.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked --offline --all-features -p allocx-graph --test panic_api` | 0c1144969db0fb8a5b3da7dbac82a5cf4e50ac64 | pass |
| SRC | `crates/allocx-graph/src/graph.rs`；`crates/allocx-graph/src/interface.rs` | source-only | 源码 | n/a | 2672fcf104a4 | unknown |
| RUN | `crates/allocx-graph/tests/topology.rs`；`crates/allocx-graph/tests/grants.rs`；`crates/allocx-graph/tests/recovery.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx-graph -p allocx-slotmap` | 2672fcf104a4 | pass |
| MIRI | `crates/allocx-graph/tests/traversal.rs`；`crates/allocx-graph/tests/topology.rs`；`crates/allocx-graph/tests/recovery.rs` | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked -p allocx-graph --lib --tests` | 2672fcf104a4 | pass |
| SERDE | `crates/allocx-graph/tests/snapshot.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx-graph --features serde --test snapshot` | 08681ecaeb7c | pass |
| TARGET | `scripts/check-dependencies.sh` | compile | thumbv6m-none-eabi | `cargo check --locked -p allocx --no-default-features --features graph --target thumbv6m-none-eabi` | 2672fcf104a4 | pass |
| LINK | `tests/no-alloc-link/src/graph_paths.rs` | compile | x86_64-unknown-linux-gnu | `scripts/check-no-alloc-link.sh`（链接和符号审计，未运行） | 2672fcf104a4 | pass |

性能记录以 [graph-v1 的同轨协议](../benchmarks/README.md#graph-measurement) 为准。无同等
错误/身份契约的操作不伪造 petgraph 对照。归档排除 bench，未据本地源码或目标检查推断
已发布包可消费。

## 本机 small 对照

快照 `2672fcf104a4`，home-7950x，CPU14，同轨每种子 8 对（种子 1/2/3，至少 10 ms/侧）。
已知最旧边摘销再重连，d=256 有向 0.0650×、无向 0.0605×，d=4096 有向 0.0039×、
无向 0.0039× 对 StableGraph。但有向、无向各有 11/14 格较慢；预留插入分别
2.43×/2.81×；复用工作区的链 BFS 分别 1.61×/2.10×，星型 BFS 分别 1.77×/2.00×。
无向首轮一次控制不稳，整轮重测后稳定。时间比不能代替空间、旧键不复活或恢复错误证据。
首要用例是高出度动态图维护，不是通用替换或相关集合的正式速度保证。

### 端点双借与按角色 BFS

生产快照 `99b0a5158852`，基线 `079d0f43dcca`，home-7950x CPU14。以同输入、同
执行顺序分别测两版（3 种子 × 8 对，A/A、B/B、AB/BA，每侧至少 20 ms）；下列比值为
**候选 / 旧实现**，不是两次上游比值相除：

| small 同轨指标 | 有向 95% 配对区间 | 无向 95% 配对区间 |
| --- | --- | --- |
| 预付点与边插入 | 0.807–0.809 | 0.804–0.809 |
| BFS，链（含取权值） | 0.747–0.750 | 0.750–0.753 |
| BFS，星（含取权值） | 0.615–0.620 | 0.634–0.635 |
| 已知旧边删后再连：度 256 / 4096 / 宽权值 | 三格上界 ≤0.799 | 三格上界 ≤0.803 |

只做端点双借，预付插入两方向均约 0.970×；同时允许跨 crate 内联入槽，约 0.807×。
全表和稀疏宽值扫描与原版本大致持平。节点/边布局及归还协议未变，图仍按边 ID 常数步摘链。

在独立的原有 graph-v1 **allocx / petgraph** 协议中，两方向的预付插入仍为 1.964× /
1.976×，链 BFS 为 1.203× / 1.557×，星 BFS 为 1.094× / 1.301×。有向 14 格中 3 格通过、
11 格慢；无向 3 格通过、10 格慢、1 格对照波动（oldest-16，加长重测后仍未定）。
不能把相对旧版的改善说成已追平上游。
