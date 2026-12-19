# `allocx-btree`：同一有序 Map/Set 的 B+ 与经典 B 树

生产库，`no_std`，可直接依赖，默认特性为空。普通依赖：allocx-core。
[清单](../../crates/allocx-btree/Cargo.toml) 未禁止发布；不表示已发布或独立归档验证通过。
下表相对 [`allocx_btree`](../../crates/allocx-btree/src/lib.rs)；门面 `btree` 对应 `allocx::btree`。

`基础` 表示无额外叶包特性，不代表所有目标均已验证。`A/B: Release` 表示分配器句柄；约束按各行补充。
`M` 为 `BTreeMap<K,V,A>`，`S` 为 `BTreeSet<K,A>`。`Q` 表示 `K: Borrow<Q>, Q: Ord + ?Sized`，区间另需 `RangeBounds<Q>`。 `S` 没有值类型，表内 `V` 约束只适用于 Map。

适用条款：[collection-common](../spec/collection-common.md)、[ordered](../spec/ordered.md)。`safety = n/a` 表示本表未据此签收安全证明，不能用测试通过替代。

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| btree.serde | `Serialize, BTreeMapDeserializeSeed, BTreeSetDeserializeSeed` | serde | 写逻辑有序 map 或序列；目标 seed 选择 B+/Classic、承接域；读入可无序和重复。 | present | exported | unspecified | ADAPTER | ORDERED-KEY | SAFE-BTREE,SAFE-BPLUS |
| btree.new | `M/S::new_in, with_backend_in, NewIn, allocator, AllocatorAware, len, is_empty` | 基础 | 无 Ord 要求；空树持句柄，不申请节点。 | present | exported | unspecified | BASE,THUMB | COLL-HANDLE | SAFE-BTREE,SAFE-BPLUS |
| btree.default | `Default for M/S` | A: Default | 只调用选定类型的默认构造。 | present | exported | unspecified | BASE | COLL-HANDLE | SAFE-BTREE,SAFE-BPLUS |
| btree.lookup | `M::get, get_key_value, contains_key; S::get, contains` | Q | 只借原键或值。缺项 None 或 false。 | present | exported | unspecified | VIEW | ORDERED-KEY | SAFE-BTREE,SAFE-BPLUS |
| btree.edit | `M::get_mut` | Q | 只独占借出命中的 V。 | present | exported | unspecified | VIEW | ORDERED-KEY | SAFE-BTREE,SAFE-BPLUS |
| btree.ends | `M::first_key_value, last_key_value; S::first, last` | 基础 | 只读端点，不需要 Ord；空树 None。 | present | exported | unspecified | VIEW | ORDERED-RANGE | SAFE-BTREE,SAFE-BPLUS |
| btree.pop | `M/S::pop_first, pop_last` | 基础 | 不要求 Ord，不分配，移出对应端点所有权。 | present | exported | unspecified | VIEW | ORDERED-KEY | SAFE-BTREE,SAFE-BPLUS |
| btree.map-insert | `M::try_insert, InsertOutcome, TreeInsertError` | K: Ord | 插入或保留旧键并交回新键与旧值。错误用 into_inputs 取回原键值对。 | present | exported | unspecified | PUT,RUN | ORDERED-KEY | SAFE-BTREE,SAFE-BPLUS |
| btree.set-insert | `S::try_insert, SetInsertOutcome, SetInsertError` | K: Ord | 重复时 AlreadyPresent 交回输入键，失败用 into_value 取回。 | present | exported | unspecified | PUT | ORDERED-KEY | SAFE-BTREE,SAFE-BPLUS |
| btree.entry | `M::try_entry, TryEntryError, Entry` | K: Ord | 命中丢弃输入键；空位缓存路径，不预留；可恢复错误还键。 | present | exported | unspecified | ENTRY | ORDERED-KEY | SAFE-BTREE,SAFE-BPLUS |
| btree.entry-edit | `Entry::key, and_modify` | 基础 | 占用时才执行修改；回调已写内容不回滚。 | present | exported | unspecified | ENTRY | ORDERED-KEY,COLL-UNWIND | SAFE-BTREE,SAFE-BPLUS |
| btree.occupied | `OccupiedEntry::key, get, get_mut, into_mut, insert` | 基础 | 无需再定位；替换只返旧值，into_mut 消耗句柄。 | present | exported | unspecified | ENTRY | ORDERED-KEY | SAFE-BTREE,SAFE-BPLUS |
| btree.entry-out | `OccupiedEntry::remove_entry, remove` | 基础 | 摘出完整键值对，或析构键并交回 V。 | present | exported | unspecified | ENTRY | ORDERED-KEY | SAFE-BTREE,SAFE-BPLUS |
| btree.vacant | `VacantEntry::key, into_key, try_insert` | 基础 | 可先取回键；插入才预留。成功给出 &mut V，失败交回 K、V。 | present | exported | unspecified | ENTRY | ORDERED-KEY | SAFE-BTREE,SAFE-BPLUS |
| btree.take | `M::remove_entry, S::take` | Q | 命中时交还实际存储的键值对或键，无申请。 | present | exported | unspecified | TAKE | ORDERED-KEY | SAFE-BTREE,SAFE-BPLUS |
| btree.remove | `M/S::remove` | Q | 摘除后丢弃键，分别返回 `Option<V>`、bool。 | present | exported | unspecified | TAKE | ORDERED-KEY | SAFE-BTREE,SAFE-BPLUS |
| btree.read | `M::iter, keys, values; S::iter; IntoIterator for &M / &S` | 基础 | 升序，双端、精确、融合；可克隆游标，不拷贝载荷。 | present | exported | unspecified | ITER | ORDERED-RANGE | SAFE-BTREE,SAFE-BPLUS |
| btree.mut | `M::iter_mut, values_mut; IntoIterator for &mut M` | 基础 | 独占访问值，键仍只读，不可克隆游标。 | present | exported | unspecified | ITER | ORDERED-RANGE | SAFE-BTREE,SAFE-BPLUS |
| btree.consume | `M/S: IntoIterator, IntoIter, SetIntoIter` | 基础 | 接管整树及句柄，双端、精确、融合，正常提前丢弃清理余项。 | present | exported | unspecified | ITER | COLL-UNWIND | SAFE-BTREE,SAFE-BPLUS |
| btree.range | `M/S::try_range, Range, SetRange, RangeError` | Q | 共享双端范围；反向或相等双排除为 InvalidBounds。 | present | exported | unspecified | RANGE,RUN | ORDERED-RANGE | SAFE-BTREE,SAFE-BPLUS |
| btree.range-mut | `M::try_range_mut, RangeMut` | Q | 同样校验边界；键共享、值独占，可双向消费，不能克隆游标。 | present | exported | unspecified | RANGE,RUN | ORDERED-RANGE | SAFE-BTREE,SAFE-BPLUS |
| btree.clone-in | `M/S::try_clone_in, TryCloneIn` | K、V: Clone | 目标分配器不需 Clone；不要求 Ord，失败 ReserveError 不返句柄。 | present | exported | unspecified | CLONE | COLL-HANDLE | SAFE-BTREE,SAFE-BPLUS |
| btree.clone | `M/S::try_clone, TryClone` | K、V、A: Clone | 复制句柄后构造独立目标；不推定同域。 | present | exported | unspecified | CLONE | COLL-HANDLE | SAFE-BTREE,SAFE-BPLUS |
| btree.stream | `M/S::try_from_iter_in, try_from_iter_with_backend_in, TryFromIterIn, MapTryFromIterError, SetTryFromIterError, MapTryFromIterErrorParts, SetTryFromIterErrorParts` | K: Ord | 返回前缀集合、失败项和未取尾流；重复项执行替换或去重。 | present | exported | unspecified | STREAM,EXP | COLL-STREAM | SAFE-BTREE,SAFE-BPLUS |
| btree.from | `M/S::try_from_iter` | K: Ord, A: Default | 构造使用默认句柄，错误仍可恢复。 | present | exported | unspecified | STREAM | COLL-ADAPTER | SAFE-BTREE,SAFE-BPLUS |
| btree.extend | `M/S::try_extend, TryExtend` | K: Ord | 借用输入，错误以 PushError 交还本项，之前的修改保留。 | present | exported | unspecified | STREAM | COLL-STREAM | SAFE-BTREE,SAFE-BPLUS |
| btree.sorted | `M/S::try_from_sorted_slots_in, try_from_sorted_slots_with_backend_in, SortedBuildError, SortedBuildCause` | K: Ord | 严格升序，Missing、Duplicate、Descending 指明位置。连同 Reserve 错误均还 A、原槽不动；成功全部置 None。 | present | exported | unspecified | SORT,RUN | ORDERED-SORTED | SAFE-BTREE,SAFE-BPLUS |
| btree.replace-run | `M::try_replace_sorted_run, RunEditError` | K: Ord | 物理连续排名、严格排序的替换槽和旧树接缝均先校验。显式整树线性重建；预留错误不动原树和所有槽；成功先发布，后析构退休项。 | present | exported | experimental | RUNEDIT | ORDERED-REBUILD,COLL-UNWIND | SAFE-BTREE,SAFE-BPLUS,SAFE-RANGEMAP |
| btree.key-window | `M::try_key_window, KeyWindow, WindowEdges, KeyWindow::try_replace` | 仅 B+；K: Ord | 不取全局排名；消费窗口时最多换入三个严格有序的槽。普通 Err 保留树和入参；发布后才析构。 | present | exported | experimental | KEYWIN,KEYWIN-MIRI | ORDERED-RANGE,COLL-UNWIND | SAFE-BPLUS,SAFE-RANGEMAP |
| btree.split-in | `M/S::try_split_off_in` | Q | 大于等于分界的项进入新分配域；失败 `BuildInError<A2>` 返目标句柄，原树不变且后端不变。 | present | exported | unspecified | REBUILD,RUN | ORDERED-REBUILD | SAFE-BTREE,SAFE-BPLUS |
| btree.split | `M/S::try_split_off` | Q, A: Clone | 克隆句柄为目标；失败只返 ReserveError，原树不变。 | present | exported | unspecified | REBUILD | ORDERED-REBUILD | SAFE-BTREE,SAFE-BPLUS |
| btree.append | `M/S::try_append` | K: Ord | 允许在同一引擎跨分配域重建。失败保留两边；成功左键右值，源空，之后才析构冲突项。 | present | exported | unspecified | REBUILD,RUN | ORDERED-REBUILD,COLL-UNWIND | SAFE-BTREE,SAFE-BPLUS |
| btree.retain | `M/S::retain` | K: Ord | 保留真项；Map 可改值。已删项和已写内容不回滚。 | present | exported | unspecified | FILTER | ORDERED-RANGE | SAFE-BTREE,SAFE-BPLUS |
| btree.extract | `M::extract_if, ExtractIf` | 构造需谓词，迭代另需 K: Ord | 惰性移出真项，提前放弃不再执行谓词。 | present | exported | unspecified | FILTER | ORDERED-RANGE | SAFE-BTREE,SAFE-BPLUS |
| btree.extract-set | `S::extract_if, SetExtractIf` | K: Ord | 构造即需 Ord；谓词只借键。 | present | exported | unspecified | FILTER | ORDERED-RANGE | SAFE-BTREE,SAFE-BPLUS |
| btree.sets | `S::union, intersection, difference, symmetric_difference, SetOperation` | K: Ord | 跨分配器与引擎，共享、有序、惰性，交并等价时偏左。 | present | exported | unspecified | SETS | ORDERED-KEY | SAFE-BTREE,SAFE-BPLUS |
| btree.relation | `S::is_subset, is_disjoint` | K: Ord | 跨分配器与引擎，不转移键。 | present | exported | unspecified | SETS | ORDERED-KEY | SAFE-BTREE,SAFE-BPLUS |
| btree.compare | `M/S: Debug, PartialEq, Eq, PartialOrd, Ord, Hash` | 对应载荷能力 | 按内容而非分配器或树形计算。 | present | exported | unspecified | VALUE | ORDERED-KEY | SAFE-BTREE,SAFE-BPLUS |
| btree.clear | `M/S::clear, Drop` | 基础 | 先置空，后清理；展开不保证余项均已析构。 | present | exported | unspecified | DROP | COLL-UNWIND | SAFE-BTREE,SAFE-BPLUS |
| btree.thread | `M/S, IntoIter, SetIntoIter 的 Send / Sync` | 基础 | 载荷与 A 均需相应能力，移动拥有型迭代器也移动存储责任。 | present | exported | unspecified | VALUE,ITER | COLL-HANDLE | SAFE-BTREE,SAFE-BPLUS |
| btree.borrow-thread | `Iter, Range, IterMut, RangeMut 的 Send / Sync` | 基础 | 共享游标按载荷 Sync；可变游标分别按载荷 Send、Sync。 | present | exported | unspecified | VALUE | ORDERED-RANGE | SAFE-BTREE,SAFE-BPLUS |
| btree.index | `M: Index<&Q>` | panic-api, Q | 查不到时 panic；无可变键下标。 | present | exported | unspecified | PAN | COLL-ADAPTER | SAFE-BTREE,SAFE-BPLUS |
| btree.convenience | `Entry::or_insert, or_insert_with; VacantEntry::insert` | panic-api | 仅空位调用构造回调，预留错 panic。 | present | exported | unspecified | PAN | COLL-ADAPTER | SAFE-BTREE,SAFE-BPLUS |
| btree.or-default | `Entry::or_default` | panic-api, V: Default | 空位才求默认值。 | present | exported | unspecified | PAN | COLL-ADAPTER | SAFE-BTREE,SAFE-BPLUS |
| btree.standard | `M/S: Extend` | panic-api, K: Ord | 无需默认分配器；失败前可已有提交。 | present | exported | unspecified | PAN | COLL-ADAPTER | SAFE-BTREE,SAFE-BPLUS |
| btree.collect | `M/S: FromIterator` | panic-api, K: Ord, A: Default | 失败 panic，不返回恢复包。 | present | exported | unspecified | PAN | COLL-ADAPTER | SAFE-BTREE,SAFE-BPLUS |
| btree.panic-split | `M/S::split_off` | panic-api, Q, A: Clone | 预留错 panic。 | present | exported | unspecified | PAN | ORDERED-REBUILD | SAFE-BTREE,SAFE-BPLUS |
| btree.panic-append | `M/S::append` | panic-api, K: Ord | 允许跨分配器；预留错 panic。 | present | exported | unspecified | PAN | ORDERED-REBUILD | SAFE-BTREE,SAFE-BPLUS |
| btree.off | `Index、Entry 便捷插入、FromIterator、Extend、split_off、append` | 未启用 panic-api | 保留显式 fallible 操作。 | present | not-exported | unspecified | PAN | COLL-ADAPTER | SAFE-BTREE,SAFE-BPLUS |
| btree.panic-map-edit | `M::insert / entry` | panic-api, K: Ord；B+ / Classic | 一次插入或准备 Entry。保留等价键代表并原样返回 InsertOutcome，Entry 仍在必要时才插入；错误转 panic，不重做定位。 | present | exported | unspecified | PAPI-ON,PAPI-RUN | COLL-ADAPTER,ORDERED-KEY | SAFE-BTREE,SAFE-BPLUS |
| btree.panic-set-insert | `S::insert` | panic-api, K: Ord；B+ / Classic | 原样返回 SetInsertOutcome，重复项交回未用的输入；预留拒绝转 panic。 | present | exported | unspecified | PAPI-ON,PAPI-RUN | COLL-ADAPTER,ORDERED-KEY | SAFE-BTREE,SAFE-BPLUS |
| btree.panic-range | `M::range / range_mut；S::range` | panic-api, Q + RangeBounds<Q>；B+ / Classic | 保留借用、双端迭代与合法空范围。仅把反向或同一键双排除的 InvalidBounds 转为 panic，不申请节点。 | present | exported | unspecified | PAPI-ON,PAPI-RUN | COLL-ADAPTER,ORDERED-RANGE | SAFE-BTREE,SAFE-BPLUS |
| btree.panic-additions-off | `M::insert / entry / range / range_mut；S::insert / range` | 未启用 panic-api | 两后端仍提供原 try 版；合法空区间与非法边界继续区分。 | present | not-exported | unspecified | PAPI-OFF | COLL-ADAPTER | SAFE-BTREE,SAFE-BPLUS |
| btree.off-diag | `diagnostic_structure 及诊断类型` | 未启用 diagnostics | 非默认导出。 | present | not-exported | unspecified | EXP | n/a | SAFE-BTREE,SAFE-BPLUS |
| btree.thumb | `包的 lib 目标` | diagnostics, thumbv6m-none-eabi | AtomicUsize 无 fetch_add，报 E0599；同目标默认构建可过。 | present | compile-error | unspecified | DIAG,THUMB,THUMB-DIAG | n/a | SAFE-BTREE,SAFE-BPLUS |
| btree.absent | `公开节点度数、可变 Set 迭代、自动排序、跨树转根` | 所有特性组合 | 布局是私有细节；有序批建不排序，append 重建不转根。 | absent | not-exported | n/a | EXP,SORT,REBUILD | n/a | n/a |
| btree.structure | `M/S::diagnostic_structure, TreeStructure` | diagnostics，宿主 | entries 只算逻辑条目；B+ internal_payload 为 None，Classic 另报内节点容量和条目。 | present | exported | unspecified | DIAG,RUN | ORDERED-RANGE | SAFE-BTREE,SAFE-BPLUS |
| btree.events | `BTreeDiagnostics, BPlusDiagnostics, BTreeMutationCounts, BPlusDiagnosticsSnapshot` | diagnostics，宿主 | 两引擎分别统计分裂、借、并等；进程级计数不是单树事件。 | present | exported | unspecified | DIAG | ORDERED-RANGE | SAFE-BTREE,SAFE-BPLUS |
| btree.probe | `M::diagnostic_search, BTreeSearchStep` | diagnostics，Classic，宿主，Q | 独立点查逐层回调深度、槽位和命中状态，非普通 get 的全局跟踪。 | present | exported | unspecified | DIAG | ORDERED-KEY | SAFE-BTREE,SAFE-BPLUS |

## 证据

源码行号按 `344263e`。本机用 rustc 1.100.1 在 `0b31a08` 分包执行全特性测试，合计 86 项通过（含文档测试）。
`RUN` 只记录该测试集的运行结果，不代表每个泛型、功能组合、析构路径都实测。

与 B+ 树名称相近的操作不共享节点布局或范围证明。区间的双端迭代不等于公开了精确剩余长度；单次结构快照也不同于全局计数。

| evidence_id | source | kind | target | command | revision | result |
| --- | --- | --- | --- | --- | --- | --- |
| PAPI-ON | `tests/traits-contract/examples/panic_surface.rs`；`scripts/check-panic-surface.py` | compile | x86_64-unknown-linux-gnu | `python3 scripts/check-panic-surface.py`（仅 btree + panic-api 的独立调用） | 0c1144969db0fb8a5b3da7dbac82a5cf4e50ac64 | pass |
| PAPI-OFF | `tests/traits-contract/examples/panic_surface.rs`；`scripts/check-panic-surface.py` | compile-fail | x86_64-unknown-linux-gnu | `python3 scripts/check-panic-surface.py`（仅 btree，逐调用核对 E0599） | 0c1144969db0fb8a5b3da7dbac82a5cf4e50ac64 | pass |
| PAPI-RUN | `crates/allocx-btree/tests/panic_api.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked --offline --all-features -p allocx-btree --test panic_api` | 0c1144969db0fb8a5b3da7dbac82a5cf4e50ac64 | pass |
| RUNEDIT | `crates/allocx-btree/src/run.rs`；`crates/allocx-btree/tests/sorted_run.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx-btree --test sorted_run` | b1899e3326d7fbc7e47a93fed2e32ff89c7b5e2c | pass |
| KEYWIN | `crates/allocx-btree/src/plus/local_edit/tests.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx-btree --lib local_tree` | d4cba7614a5fc76cfbe26778a848b3f62124e0fe | pass |
| KEYWIN-MIRI | `crates/allocx-btree/src/plus/local_edit/tests.rs` | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked -p allocx-btree --lib local_tree` | d4cba7614a5fc76cfbe26778a848b3f62124e0fe | pass |
| ADAPTER | `crates/allocx/tests/serde_collections.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx --all-features --test serde_collections` | ebc8f0f6ad5842285b74cad7c56de95494f59c19 | pass |
| EXP | `crates/allocx-btree/src/lib.rs` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| BASE | `crates/allocx-btree/src/map.rs`；`crates/allocx-btree/src/set.rs` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| VIEW | `crates/allocx-btree/src/map.rs`；`crates/allocx-btree/src/set.rs` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| PUT | `crates/allocx-btree/src/map.rs`；`crates/allocx-btree/src/set.rs` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| ENTRY | `crates/allocx-btree/src/map.rs`；`crates/allocx-btree/src/entry.rs` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| TAKE | `crates/allocx-btree/src/map.rs`；`crates/allocx-btree/src/set.rs` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| ITER | `crates/allocx-btree/src/map.rs`；`crates/allocx-btree/src/iter.rs`；`crates/allocx-btree/src/iter.rs`；`crates/allocx-btree/src/set.rs`；`crates/allocx-btree/src/set/iter.rs` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| RANGE | `crates/allocx-btree/src/map.rs`；`crates/allocx-btree/src/iter.rs`；`crates/allocx-btree/src/set.rs`；`crates/allocx-btree/src/set/iter.rs` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| CLONE | `crates/allocx-btree/src/map.rs`；`crates/allocx-btree/src/set.rs` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| STREAM | `crates/allocx-btree/src/map.rs`；`crates/allocx-btree/src/set.rs` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| SORT | `crates/allocx-btree/src/map.rs`；`crates/allocx-btree/src/set.rs`；`crates/allocx-btree/src/classic/build.rs` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| REBUILD | `crates/allocx-btree/src/map.rs`；`crates/allocx-btree/src/set.rs` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| FILTER | `crates/allocx-btree/src/map.rs`；`crates/allocx-btree/src/classic/filter.rs`；`crates/allocx-btree/src/set.rs` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| SETS | `crates/allocx-btree/src/set.rs`；`crates/allocx-btree/src/set/iter.rs` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| VALUE | `crates/allocx-btree/src/map.rs`；`crates/allocx-btree/src/set.rs`；`crates/allocx-btree/src/iter.rs` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| DROP | `crates/allocx-btree/src/map.rs`；`crates/allocx-btree/src/set.rs` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| PAN | `crates/allocx-btree/src/map.rs`；`crates/allocx-btree/src/set.rs`；`crates/allocx-btree/src/entry.rs` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| DIAG | `crates/allocx-btree/src/backend.rs`；`crates/allocx-btree/src/map.rs`；`crates/allocx-btree/src/set.rs` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| RUN | `crates/allocx-btree/tests/apis.rs`；`crates/allocx-btree/tests/auto_traits.rs`；`crates/allocx-btree/tests/clone_prefix.rs`；`crates/allocx-btree/tests/cursors.rs`；`crates/allocx-btree/tests/lookups.rs`；`crates/allocx-btree/tests/range_forks.rs`；`crates/allocx-btree/tests/rebuild.rs`；`crates/allocx-btree/tests/reservations.rs`；`crates/allocx-btree/tests/sorted.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked --offline -j 4 -p allocx-btree --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| THUMB | `crates/allocx-btree/src/lib.rs` | compile | thumbv6m-none-eabi | `cargo check --locked --offline --target thumbv6m-none-eabi -p allocx-btree` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| THUMB-DIAG | `crates/allocx-btree/src/classic/diagnostics.rs` | compile | thumbv6m-none-eabi | `cargo check --locked --offline --target thumbv6m-none-eabi -p allocx-btree --features diagnostics` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | fail |

本页安全列如列出 `SAFE-BTREE`，指[组件论证与缺口](../safety/ordered.md#SAFE-BTREE)，不是单项安全签收。
