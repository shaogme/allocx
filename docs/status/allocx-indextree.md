# `allocx-indextree`：表内身份与可恢复的有序森林

默认特性为空；生产代码 `no_std`、`forbid(unsafe_code)`，只依赖 Core 和
[SlotMap](allocx-slotmap.md)（传递 Vec）。`allocx::indextree` 只在显式启用
门面 `indextree` 时导出，不打开门面的 `slotmap` 或 `vec`。上游 indextree
4.9.2 是开发态比较器，不是兼容层或生产依赖。

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| indextree.serde | `Forest::snapshot_v1 / ForestSeed` | feature = "serde" | 显式版本化快照以深度与值保留有序森林；验证深度、重发新键，不复原旧节点身份。 | present | exported | unspecified | SERDE | COLL-ADAPTER | n/a |
| indextree.new | `Forest / DefaultTag / new_in / with_tag_in / try_with_capacity_in / try_with_capacity_and_tag_in / AllocatorAware / NewIn / TryWithCapacityIn` | 基础 | 空构造零块，显式分配器；预留不创建节点。 | present | exported | experimental | SRC,NATIVE,TARGET,LINK | COLL-HANDLE,CORE-CAPABILITY | SAFE-INDEXTREE |
| indextree.key | `NodeId / NodeRef / node / get / get_mut` | 基础 | 搬迁和结构编辑不改键；删除和清空后原实例内不复活；不同标签拒编，同标签异实例可能命中；只暴露值的可变借用。 | present | exported | experimental | SRC,NATIVE,MIRI,TAG | COLL-HANDLE,COLL-UNWIND | SAFE-INDEXTREE,SAFE-SLOTMAP |
| indextree.storage | `try_reserve_nodes / try_reserve_nodes_with / requested_bytes / granted_bytes / usable_slot_capacity / insertion_headroom / TryReserve` | 基础 | 只消费完整授权槽；过期历史与退休槽保留；拒绝不改容量和旧结构；精确归还请求独立于授权量。 | present | exported | experimental | SRC,NATIVE,MIRI | CORE-RECOVERY,SEQ-STORAGE,C5 | SAFE-INDEXTREE,SAFE-SLOTMAP |
| indextree.insert | `Position / try_insert_at / try_insert_at_with_policy / InsertError / InsertErrorKind` | 基础 | 先验证位置再分配；提交新叶，无防环遍历；普通失败返还 T。 | present | exported | experimental | SRC,NATIVE,MIRI,LINK | CORE-RECOVERY,COLL-UNWIND | SAFE-INDEXTREE |
| indextree.panic-edit | `Forest::reserve_nodes / insert_at_or_panic` | panic-api | 预留不发节点 ID；成功加一片叶并返回 NodeId<Tag>。先验证父/兄弟位置，再区分失效位置和预留拒绝；拒绝不改变根序或节点身份。 | present | exported | experimental | PAPI-ON,PAPI-RUN | COLL-ADAPTER,CORE-RECOVERY,COLL-UNWIND | SAFE-INDEXTREE |
| indextree.panic-additions-off | `Forest::reserve_nodes / insert_at_or_panic` | 未启用 panic-api | try 版仍拒绝并交还输入；换父、防环与缺席仍可判断。 | present | not-exported | experimental | PAPI-OFF | COLL-ADAPTER | SAFE-INDEXTREE |
| indextree.move | `move_subtree / make_root_last / NodeRole / EditError / MissingNode` | 基础 | 重新接线，不搬值、不分配；同父定次操作；跨父最坏按目标深度排除环。 | present | exported | experimental | SRC,NATIVE,MIRI,LINK | COLL-HANDLE,COLL-UNWIND | SAFE-INDEXTREE |
| indextree.erase | `remove_promote_children / erase_subtree / clear` | 基础 | 提升直接孩子与销毁后代分别显式指定；逐节点结束所有权后执行析构；展开后保留合法幸存结构。 | present | exported | experimental | SRC,NATIVE,MIRI,LINK | COLL-UNWIND | SAFE-INDEXTREE,SAFE-SLOTMAP |
| indextree.walk | `roots / children / ancestors_including_self / preorder_including_self / events / Siblings / Ancestors / Preorder / Events / Event` | 基础 | 根与直接子代保持有序且可双端读取；DFS 有界于指定子树，不递归、不申请；不以槽序冒充拓扑序。 | present | exported | experimental | SRC,NATIVE,MIRI | COLL-HANDLE,COLL-UNWIND | SAFE-INDEXTREE |
| indextree.root-entries | `root_entries / RootEntries` | 基础 | 只读根键与根值；跟随真实有序链接，最多两次地址预测失配，反向/两端交错不重复；不新增写状态或堆块。 | present | exported | experimental | ROOTVAL,ROOTMIRI | COLL-HANDLE,COLL-UNWIND | SAFE-INDEXTREE,SAFE-SLOTMAP |
| indextree.absent | `raw key import / cross-forest graft / get_many_mut / BFS / 跨实例保键 Serde` | 全部 | 不提供跨实例身份、跨分配域转接、同时可变节点借用、隐式 BFS 缓冲或键的传输协议。 | absent | not-exported | n/a | SRC | n/a | n/a |

## 证据

| evidence_id | source | kind | target | command | revision | result |
| --- | --- | --- | --- | --- | --- | --- |
| PAPI-ON | `tests/traits-contract/examples/panic_surface.rs`；`scripts/check-panic-surface.py` | compile | x86_64-unknown-linux-gnu | `python3 scripts/check-panic-surface.py`（仅 indextree + panic-api 的独立调用） | 0c1144969db0fb8a5b3da7dbac82a5cf4e50ac64 | pass |
| PAPI-OFF | `tests/traits-contract/examples/panic_surface.rs`；`scripts/check-panic-surface.py` | compile-fail | x86_64-unknown-linux-gnu | `python3 scripts/check-panic-surface.py`（仅 indextree，逐调用核对 E0599） | 0c1144969db0fb8a5b3da7dbac82a5cf4e50ac64 | pass |
| PAPI-RUN | `crates/allocx-indextree/tests/panic_api.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked --offline --all-features -p allocx-indextree --test panic_api` | 0c1144969db0fb8a5b3da7dbac82a5cf4e50ac64 | pass |
| SRC | `crates/allocx-indextree/src/forest.rs`；`crates/allocx-indextree/Cargo.toml` | source-only | 源码 | n/a | 3ee6d31e6a056cf822e6ff5aac5d469a095a9f61 | unknown |
| NATIVE | `crates/allocx-indextree/tests/forest.rs`；`crates/allocx-indextree/tests/grants.rs`；`crates/allocx-indextree/tests/model.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx-indextree --tests` | 3ee6d31e6a056cf822e6ff5aac5d469a095a9f61 | pass |
| TAG | `crates/allocx-indextree/src/forest.rs` | compile-fail | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx-indextree --doc` | 3ee6d31e6a056cf822e6ff5aac5d469a095a9f61 | pass |
| SERDE | `crates/allocx-indextree/tests/snapshot.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx-indextree --features serde --test snapshot` | 08681ecaeb7c | pass |
| MIRI | `crates/allocx-indextree/tests/forest.rs`；`crates/allocx-indextree/tests/grants.rs`；`crates/allocx-indextree/tests/model.rs` | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked -p allocx-indextree --lib --tests` | 3ee6d31e6a056cf822e6ff5aac5d469a095a9f61 | pass |
| TARGET | `scripts/check-dependencies.sh` | compile | thumbv6m-none-eabi | `cargo check --locked -p allocx --no-default-features --features indextree --target thumbv6m-none-eabi` | 3ee6d31e6a056cf822e6ff5aac5d469a095a9f61 | pass |
| LINK | `tests/no-alloc-link/src/indextree_paths.rs`；`scripts/check-no-alloc-link.sh` | compile | x86_64-unknown-linux-gnu | `sh scripts/check-no-alloc-link.sh` | 3ee6d31e6a056cf822e6ff5aac5d469a095a9f61 | pass |
| ROOTVAL | `crates/allocx-indextree/tests/model.rs`；`crates/allocx-indextree/tests/forest.rs`；`crates/allocx-indextree/tests/grants.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx-indextree --release --all-features` | c9236bdde3d6f4fffcc460b62482761b211e1256 | pass |
| ROOTMIRI | `crates/allocx-indextree/tests/model.rs`；`crates/allocx-indextree/tests/forest.rs` | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked -p allocx-indextree --lib --tests` | c9236bdde3d6f4fffcc460b62482761b211e1256 | pass |

原生与严格来源解释执行采用分开的尺寸：原生深链 30,000 节点、独立模型 12 个种子；
Miri CI 的小模型和短链不取代原生样本。本机链接验证检查宿主常规、panic-api、
inspect-ext 和 serde 四种夹具模式下的符号；夹具确实链接到森林编辑和删除，
不代表运行过裸机或其它系统的全部路径。计时不用于证明安全，详见
[基准协议](../benchmarks/README.md)；根、孩子、世代及析构证明见
[SAFE-INDEXTREE](../safety/indextree.md#SAFE-INDEXTREE)。
