# `allocx-binary-heap`：逐项追加与整批堆化

生产库，`no_std`，可直接依赖，默认特性为空。普通依赖：allocx-core、allocx-vec。
[清单](../../crates/allocx-binary-heap/Cargo.toml) 未禁止发布；不表示已发布或独立归档验证通过。
下表相对 [`allocx_binary_heap`](../../crates/allocx-binary-heap/src/lib.rs)；门面 `binary-heap` 对应 `allocx::binary_heap`。

`基础` 表示无额外叶包特性，不代表所有目标均已验证。`A/B: Release` 表示分配器句柄；约束按各行补充。
未标类型的方法属于 `BinaryHeap<T,A>`。`Ord` 表示附加 `T: Ord`；存储、克隆和普通迭代本身不要求可排序。

适用条款：[collection-common](../spec/collection-common.md)、[sequence](../spec/sequence.md)。`safety = n/a` 表示本表未据此签收安全证明，不能用测试通过替代。

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| binary-heap.serde | `Serialize, BinaryHeapDeserializeSeed` | serde | 借用遍历序写出；读回使用指定域逐项建最大堆，只保证多重集与优先级。 | present | exported | unspecified | ADAPTER | SEQ-HEAP | SAFE-BINARY-HEAP |
| binary-heap.new | `new_in / NewIn, allocator / AllocatorAware, len, usable_capacity, is_empty` | 基础 | 空构造无申请，观察不移交。 | present | exported | unspecified | BASE,APPEND | COLL-HANDLE | SAFE-BINARY-HEAP |
| binary-heap.cap | `try_with_capacity_in / TryWithCapacityIn` | 基础 | 按元素预留，失败只返 ReserveError。 | present | exported | unspecified | BASE | SEQ-STORAGE | SAFE-BINARY-HEAP |
| binary-heap.policy | `try_with_capacity_with_policy_in, try_reserve, try_reserve_with / TryReserve` | 基础 | 传入的两项策略只作用于新的票；可用容量已足时不重签。 | present | exported | unspecified | GRANT,APPEND | SEQ-STORAGE | SAFE-BINARY-HEAP |
| binary-heap.grant | `allocation_request, requested_bytes, requested_capacity, granted_bytes, spare_capacity` | 基础 | 分开观察原布局、授权及元素容量；不暴露未初始化值。 | present | exported | unspecified | GRANT | SEQ-STORAGE | SAFE-BINARY-HEAP |
| binary-heap.clone-in | `try_clone_in / TryCloneIn` | 基础 | T: Clone；向 B 复制内部顺序，不重比，失败不返 B。 | present | exported | unspecified | COPY | COLL-HANDLE | SAFE-BINARY-HEAP |
| binary-heap.clone | `try_clone / TryClone` | 基础 | 再需 A: Clone；复制出的句柄不证明同域。 | present | exported | unspecified | COPY | COLL-HANDLE | SAFE-BINARY-HEAP |
| binary-heap.clear | `clear` | 基础 | 保留容量，委托 Vec 倒序清理。 | present | exported | unspecified | BASE | COLL-UNWIND | SAFE-BINARY-HEAP |
| binary-heap.ref | `iter, IntoIterator for &BinaryHeap` | 基础 | 共享切片迭代，堆内顺序，不是有序输出。 | present | exported | unspecified | ITER | SEQ-HEAP | SAFE-BINARY-HEAP |
| binary-heap.consume | `IntoIterator for BinaryHeap` | 基础 | 按值交给 allocx_vec::IntoIter，持原句柄和剩余值。 | present | exported | unspecified | ITER | COLL-UNWIND | SAFE-BINARY-HEAP |
| binary-heap.peek | `peek` | Ord | 只借最大项，空 None。 | present | exported | unspecified | SIFT | SEQ-HEAP | SAFE-BINARY-HEAP |
| binary-heap.push | `try_push, try_push_with / TryPush, PushError` | Ord | 预留错误还值；比较展开不退已增容量，不保证交回输入。 | present | exported | unspecified | SIFT,RUN,APPEND | SEQ-HEAP | SAFE-BINARY-HEAP |
| binary-heap.pop | `pop` | Ord | 先比较后移出最大项，空 None。 | present | exported | unspecified | SIFT | SEQ-HEAP | SAFE-BINARY-HEAP |
| binary-heap.sort | `into_sorted_vec` | Ord | 消费堆，返回升序 Vec；比较展开不返回原堆。 | present | exported | unspecified | SIFT | SEQ-HEAP | SAFE-BINARY-HEAP |
| binary-heap.heapify | `from_vec` | Ord | 消费同型 Vec，线性堆化复用原块和句柄。 | present | exported | unspecified | BATCH,RUN,GRANT,GRANT-MIRI | SEQ-HEAP | SAFE-BINARY-HEAP |
| binary-heap.batch | `try_append_batch, try_append_batch_with, BatchError` | Ord | 非空需总长度个 usize；溢出、工作区不足或Exchange 包装的交换失败保留双方，比较发生在唯一可能的预留之前，成功清空输入但留容量。 | present | exported | unspecified | BATCH,RUN,APPEND | SEQ-HEAP,SEQ-RANGE | SAFE-BINARY-HEAP |
| binary-heap.build | `try_from_iter_in / TryFromIterIn, TryFromIterError` | Ord | 逐项构建，不是批建；错误持部分堆、失败项及尾流。 | present | exported | unspecified | STREAM | COLL-STREAM | SAFE-BINARY-HEAP |
| binary-heap.default | `TryFromIterIn::try_from_iter` | Ord | A: Default，仍可恢复。 | present | exported | unspecified | STREAM | COLL-ADAPTER | SAFE-BINARY-HEAP |
| binary-heap.extend | `try_extend, try_extend_with / TryExtend` | Ord | 逐次 push；首个拒绝项还给调用者，已成功部分保持堆序。 | present | exported | unspecified | STREAM,APPEND | COLL-STREAM | SAFE-BINARY-HEAP |
| binary-heap.panic | `push` | panic-api, Ord | 申请失败 panic。 | present | exported | unspecified | PAN | COLL-ADAPTER | SAFE-BINARY-HEAP |
| binary-heap.from | `FromIterator<T>` | panic-api, Ord | A: Default；失败 panic。 | present | exported | unspecified | PAN | COLL-ADAPTER | SAFE-BINARY-HEAP |
| binary-heap.standard | `Extend<T>` | panic-api, Ord | 不要求 A 默认值，失败 panic。 | present | exported | unspecified | PAN | COLL-ADAPTER | SAFE-BINARY-HEAP |
| binary-heap.off | `push, FromIterator, Extend` | 未启用 panic-api | 保持 fallible 入口。 | present | not-exported | unspecified | PAN | COLL-ADAPTER | SAFE-BINARY-HEAP |
| binary-heap.panic-capacity | `BinaryHeap::with_capacity_in / reserve` | panic-api | 空堆以显式 A 按原策略预留；拒绝转 panic，已有堆序不变。两项均不要求 T: Ord，不替代可恢复批写。 | present | exported | unspecified | PAPI-ON,PAPI-RUN | COLL-ADAPTER,SEQ-STORAGE | SAFE-BINARY-HEAP |
| binary-heap.panic-additions-off | `BinaryHeap::with_capacity_in / reserve` | 未启用 panic-api | 预留及携带 BatchError 的 try_append_batch[_with] 保持可恢复。 | present | not-exported | unspecified | PAPI-OFF | COLL-ADAPTER | SAFE-BINARY-HEAP |
| binary-heap.absent | `iter_mut, peek_mut, 堆间 append` | 所有特性组合 | 不提供堆内可变切片或堆间块转交。 | absent | not-exported | n/a | ITER,BASE,BATCH | n/a | n/a |

## 证据

堆的普通构造、增长和克隆仍为精确签发；显式预留可接受额外授权。向量堆化和升序转换保留实际句柄和票，不把额外授权槽当作堆节点。
本组件用 `usable_capacity()` 表示可用容量，不保留 `capacity()` 别名。它描述当代授权，不是已初始化长度、归还布局或底层占用。策略类型可经 `allocx_core::typed::ReservePolicy` 或门面 `allocx::core::typed::ReservePolicy` 使用。

源码行号按 `344263e`。本机用 rustc 1.100.1 在 `0b31a08` 分包执行全特性测试，合计 13 项通过（含文档测试）。
`RUN` 只记录该测试集的运行结果，不代表每个泛型、功能组合、析构路径都实测。

`try_append_batch` 的工作区由调用者提供，比较失败后其内容未指定；堆和输入向量的结构保证并不覆盖元素内部可变性的外部影响。

| evidence_id | source | kind | target | command | revision | result |
| --- | --- | --- | --- | --- | --- | --- |
| PAPI-ON | `tests/traits-contract/examples/panic_surface.rs`；`scripts/check-panic-surface.py` | compile | x86_64-unknown-linux-gnu | `python3 scripts/check-panic-surface.py`（仅 binary-heap + panic-api 的独立调用） | 0c1144969db0fb8a5b3da7dbac82a5cf4e50ac64 | pass |
| PAPI-OFF | `tests/traits-contract/examples/panic_surface.rs`；`scripts/check-panic-surface.py` | compile-fail | x86_64-unknown-linux-gnu | `python3 scripts/check-panic-surface.py`（仅 binary-heap，逐调用核对 E0599） | 0c1144969db0fb8a5b3da7dbac82a5cf4e50ac64 | pass |
| PAPI-RUN | `crates/allocx-binary-heap/tests/panic_api.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked --offline --all-features -p allocx-binary-heap --test panic_api` | 0c1144969db0fb8a5b3da7dbac82a5cf4e50ac64 | pass |
| ADAPTER | `crates/allocx/tests/serde_collections.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx --all-features --test serde_collections` | ebc8f0f6ad5842285b74cad7c56de95494f59c19 | pass |
| BASE | `crates/allocx-binary-heap/src/lib.rs:36,43,87,94,151` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| COPY | `crates/allocx-binary-heap/src/lib.rs:51,125,142` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| ITER | `crates/allocx-binary-heap/src/lib.rs:120,428,437` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| SIFT | `crates/allocx-binary-heap/src/lib.rs:220,279,308,413` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| BATCH | `crates/allocx-binary-heap/src/lib.rs:23,227,242` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| STREAM | `crates/allocx-binary-heap/src/lib.rs:41,156,162,203,212`；`crates/allocx-core/src/capabilities.rs:157` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| PAN | `crates/allocx-binary-heap/src/lib.rs:185,193,421` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| RUN | `crates/allocx-binary-heap/tests/batch.rs`；`crates/allocx-binary-heap/tests/heap.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked --offline -j 4 -p allocx-binary-heap --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| GRANT | `crates/allocx-binary-heap/tests/grant_policy.rs` | native | x86_64-unknown-linux-gnu | `cargo test -p allocx-binary-heap --all-features --test grant_policy` | c632bed4be2274efd2b5d69d38daa4af606d1ad7 | pass |
| GRANT-MIRI | `crates/allocx-binary-heap/tests/grant_policy.rs` | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test -p allocx-binary-heap --all-features --test grant_policy` | c632bed4be2274efd2b5d69d38daa4af606d1ad7 | pass |
| APPEND | `crates/allocx-binary-heap/tests/grant_policy.rs`；`crates/allocx-binary-heap/tests/batch.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked --all-features -p allocx-binary-heap --test grant_policy --test batch` | a9319b993faabfdb745874b642167a0227fbb387 | pass |

本页安全列如列出 `SAFE-BINARY-HEAP`，指[组件论证与缺口](../safety/sequence.md#SAFE-BINARY-HEAP)，不是单项安全签收。
