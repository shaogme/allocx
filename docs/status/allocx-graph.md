# `allocx-graph`：带世代键的动态多重图

`no_std`、禁止 unsafe、默认 feature 为空；正常依赖只含 Core、SlotMap、Vec 与 BitVec。
`allocx::graph` 为可选门面；选择 graph 不打开门面的 slotmap、vec 和 bitvec。开发对照
`petgraph=0.8.3` 不进入生产依赖图。当前不做紧凑无向点对表、不迁移为 CSR、不自动做
Topo/SCC/Dijkstra；不提供跨实例保键 Clone、Serde 或全局图品牌。

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| graph.keys | `DiGraph / UnGraph / Graph / NodeId / EdgeId / DefaultTag` | 基础 | 表内身份，不随无关编辑或缓冲区移动变化；删除换代，异图同标签仍可碰巧匹配。 | present | exported | experimental | SRC,RUN,MIRI | COLL-HANDLE | SAFE-GRAPH |
| graph.storage | `with_allocators / with_tag_and_allocators / node_allocator / edge_allocator / node_storage / edge_storage / try_reserve_nodes_with / try_reserve_edges_with` | 基础 | 空图无申请；每次预留仅变一张表，独立按原请求归还。 | present | exported | experimental | SRC,RUN,MIRI | CORE-RECOVERY,C5 | SAFE-GRAPH |
| graph.edit | `try_add_node / try_link / *_with_policy / unlink / take_isolated_node / try_extract_node_into / RemovedEdges` | 基础 | 拒绝返输入；按 ID 摘边常数步；拆节点预付输出，不先删走客户边而后申请。 | present | exported | experimental | SRC,RUN,MIRI | CORE-RECOVERY,COLL-UNWIND | SAFE-GRAPH |
| graph.view | `node / edge / endpoints / node_weight_mut / edge_weight_mut / nodes / edges / EdgeRef / Edges / incident_edges / edges_between / neighbors / out_edges / in_edges / *_count / undirected_degree` | 按方向选择部分入口 | 唯一关联只产出一次自环；无向度数计两个端点。全表扫描扫历史槽，空洞不是活项。 | present | exported | experimental | SRC,RUN,MIRI | COLL-HANDLE | SAFE-GRAPH |
| graph.walk | `BfsScratch / DfsScratch / ScratchStats / try_bfs[_out] / try_dfs[_out]` | 对应方向 | 调用方提供两个 scratch 端点；开始失败不改图，已预留后续步不申请。 | present | exported | experimental | SRC,RUN,MIRI,LINK,TARGET | CORE-RECOVERY,WS-PRODUCTION | SAFE-GRAPH |

## 运行证据

| evidence_id | source | kind | target | command | revision | result |
| --- | --- | --- | --- | --- | --- | --- |
| SRC | `crates/allocx-graph/src/graph.rs`；`crates/allocx-graph/src/interface.rs` | source-only | 源码 | n/a | 2672fcf104a4 | unknown |
| RUN | `crates/allocx-graph/tests/topology.rs`；`crates/allocx-graph/tests/grants.rs`；`crates/allocx-graph/tests/recovery.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx-graph -p allocx-slotmap` | 2672fcf104a4 | pass |
| MIRI | `crates/allocx-graph/tests/traversal.rs`；`crates/allocx-graph/tests/topology.rs`；`crates/allocx-graph/tests/recovery.rs` | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked -p allocx-graph --lib --tests` | 2672fcf104a4 | pass |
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
