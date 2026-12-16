# `allocx-bplus`：B+ 树的有序操作

生产库，`no_std`，可直接依赖，默认特性为空。普通依赖：allocx-core。
[清单](../../crates/allocx-bplus/Cargo.toml) 未禁止发布；不表示已发布或独立归档验证通过。
下表相对 [`allocx_bplus`](../../crates/allocx-bplus/src/lib.rs)；门面 `bplus` 对应 `allocx::bplus`。

`基础` 表示无额外叶包特性，不代表所有目标均已验证。`A/B: Release` 表示分配器句柄；约束按各行补充。
`M` 为 `BPlusTreeMap<K,V,A>`，`S` 为 `BPlusTreeSet<K,A>`。`Q` 表示 `K: Borrow<Q>, Q: Ord + ?Sized`，区间另需 `RangeBounds<Q>`。 `S` 没有值类型，表内 `V` 约束只适用于 Map。

适用条款：[collection-common](../spec/collection-common.md)、[ordered](../spec/ordered.md)。`safety = n/a` 表示本表未据此签收安全证明，不能用测试通过替代。

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| bplus.new | `M/S::new_in, NewIn, allocator, AllocatorAware, len, is_empty` | 基础 | 无 Ord 要求；空树持句柄，不申请节点。 | present | exported | unspecified | BASE,THUMB | COLL-HANDLE | SAFE-BPLUS |
| bplus.default | `Default for M/S` | A: Default | 只调用选定类型的默认构造。 | present | exported | unspecified | BASE | COLL-HANDLE | SAFE-BPLUS |
| bplus.lookup | `M::get, get_key_value, contains_key; S::get, contains` | Q | 只借原键或值。缺项 None 或 false。 | present | exported | unspecified | VIEW | ORDERED-KEY | SAFE-BPLUS |
| bplus.edit | `M::get_mut` | Q | 只独占借出命中的 V。 | present | exported | unspecified | VIEW | ORDERED-KEY | SAFE-BPLUS |
| bplus.ends | `M::first_key_value, last_key_value; S::first, last` | 基础 | 只读端点，不需要 Ord；空树 None。 | present | exported | unspecified | VIEW | ORDERED-RANGE | SAFE-BPLUS |
| bplus.pop | `M/S::pop_first, pop_last` | 基础 | 不要求 Ord，不分配，移出对应端点所有权。 | present | exported | unspecified | VIEW | ORDERED-KEY | SAFE-BPLUS |
| bplus.map-insert | `M::try_insert, InsertOutcome, TreeInsertError` | K: Ord | 插入或保留旧键并交回新键与旧值。错误用 into_inputs 取回原键值对。 | present | exported | unspecified | PUT,RUN | ORDERED-KEY | SAFE-BPLUS |
| bplus.set-insert | `S::try_insert, SetInsertOutcome, SetInsertError` | K: Ord | 重复时 AlreadyPresent 交回输入键，失败用 into_value 取回。 | present | exported | unspecified | PUT | ORDERED-KEY | SAFE-BPLUS |
| bplus.entry | `M::try_entry, TryEntryError, Entry` | K: Ord | 命中丢弃输入键；空位缓存路径，不预留；可恢复错误还键。 | present | exported | unspecified | ENTRY | ORDERED-KEY | SAFE-BPLUS |
| bplus.entry-edit | `Entry::key, and_modify` | 基础 | 占用时才执行修改；回调已写内容不回滚。 | present | exported | unspecified | ENTRY | ORDERED-KEY,COLL-UNWIND | SAFE-BPLUS |
| bplus.occupied | `OccupiedEntry::key, get, get_mut, into_mut, insert` | 基础 | 无需再定位；替换只返旧值，into_mut 消耗句柄。 | present | exported | unspecified | ENTRY | ORDERED-KEY | SAFE-BPLUS |
| bplus.entry-out | `OccupiedEntry::remove_entry, remove` | 基础 | 摘出完整键值对，或析构键并交回 V。 | present | exported | unspecified | ENTRY | ORDERED-KEY | SAFE-BPLUS |
| bplus.vacant | `VacantEntry::key, into_key, try_insert` | 基础 | 可先取回键；插入才预留。成功给出 &mut V，失败交回 K、V。 | present | exported | unspecified | ENTRY | ORDERED-KEY | SAFE-BPLUS |
| bplus.take | `M::remove_entry, S::take` | Q | 命中时交还实际存储的键值对或键，无申请。 | present | exported | unspecified | TAKE | ORDERED-KEY | SAFE-BPLUS |
| bplus.remove | `M/S::remove` | Q | 摘除后丢弃键，分别返回 `Option<V>`、bool。 | present | exported | unspecified | TAKE | ORDERED-KEY | SAFE-BPLUS |
| bplus.read | `M::iter, keys, values; S::iter; IntoIterator for &M / &S` | 基础 | 升序，双端、精确、融合；可克隆游标，不拷贝载荷。 | present | exported | unspecified | ITER | ORDERED-RANGE | SAFE-BPLUS |
| bplus.mut | `M::iter_mut, values_mut; IntoIterator for &mut M` | 基础 | 独占访问值，键仍只读，不可克隆游标。 | present | exported | unspecified | ITER | ORDERED-RANGE | SAFE-BPLUS |
| bplus.consume | `M/S: IntoIterator, IntoIter, SetIntoIter` | 基础 | 接管整树及句柄，双端、精确、融合，正常提前丢弃清理余项。 | present | exported | unspecified | ITER | COLL-UNWIND | SAFE-BPLUS |
| bplus.range | `M/S::try_range, Range, SetRange, RangeError` | Q | 共享双端范围；反向或相等双排除为 InvalidBounds。 | present | exported | unspecified | RANGE,RUN | ORDERED-RANGE | SAFE-BPLUS |
| bplus.range-mut | `M::try_range_mut, RangeMut` | Q | 同样校验边界；键共享、值独占，可双向消费，不能克隆游标。 | present | exported | unspecified | RANGE,RUN | ORDERED-RANGE | SAFE-BPLUS |
| bplus.clone-in | `M/S::try_clone_in, TryCloneIn` | K、V: Clone | 目标 B 不需 Clone；不要求 Ord，失败 ReserveError 不返 B。 | present | exported | unspecified | CLONE | COLL-HANDLE | SAFE-BPLUS |
| bplus.clone | `M/S::try_clone, TryClone` | K、V、A: Clone | 复制句柄后构造独立目标；不推定同域。 | present | exported | unspecified | CLONE | COLL-HANDLE | SAFE-BPLUS |
| bplus.stream | `M/S::try_from_iter_in, TryFromIterIn, MapTryFromIterError, SetTryFromIterError, MapTryFromIterErrorParts, SetTryFromIterErrorParts` | K: Ord | 返回前缀集合、失败项和未取尾流；重复项执行替换或去重。 | present | exported | unspecified | STREAM,EXP | COLL-STREAM | SAFE-BPLUS |
| bplus.from | `M/S::try_from_iter` | K: Ord, A: Default | 构造使用默认句柄，错误仍可恢复。 | present | exported | unspecified | STREAM | COLL-ADAPTER | SAFE-BPLUS |
| bplus.extend | `M/S::try_extend, TryExtend` | K: Ord | 借用输入，错误以 PushError 交还本项，之前的修改保留。 | present | exported | unspecified | STREAM | COLL-STREAM | SAFE-BPLUS |
| bplus.sorted | `M/S::try_from_sorted_slots_in, SortedBuildError, SortedBuildCause` | K: Ord | 严格升序，Missing、Duplicate、Descending 指明位置。连同 Reserve 错误均还 A、原槽不动；成功全部置 None。 | present | exported | unspecified | SORT,RUN | ORDERED-SORTED | SAFE-BPLUS |
| bplus.split-in | `M/S::try_split_off_in` | Q | 大于等于分界的项进入 B；失败 `BuildInError<B>` 返目标句柄，原树不变。 | present | exported | unspecified | REBUILD,RUN | ORDERED-REBUILD | SAFE-BPLUS |
| bplus.split | `M/S::try_split_off` | Q, A: Clone | 克隆句柄为目标；失败只返 ReserveError，原树不变。 | present | exported | unspecified | REBUILD | ORDERED-REBUILD | SAFE-BPLUS |
| bplus.append | `M/S::try_append` | K: Ord | 允许跨 B 重建。失败保留两边；成功左键右值，源空，之后才析构冲突项。 | present | exported | unspecified | REBUILD,RUN | ORDERED-REBUILD,COLL-UNWIND | SAFE-BPLUS |
| bplus.retain | `M/S::retain` | K: Ord | 保留真项；Map 可改值。已删项和已写内容不回滚。 | present | exported | unspecified | FILTER | ORDERED-RANGE | SAFE-BPLUS |
| bplus.extract | `M::extract_if, ExtractIf` | 构造需谓词，迭代另需 K: Ord | 惰性移出真项，提前放弃不再执行谓词。 | present | exported | unspecified | FILTER | ORDERED-RANGE | SAFE-BPLUS |
| bplus.extract-set | `S::extract_if, SetExtractIf` | K: Ord | 构造即需 Ord；谓词只借键。 | present | exported | unspecified | FILTER | ORDERED-RANGE | SAFE-BPLUS |
| bplus.sets | `S::union, intersection, difference, symmetric_difference, SetOperation` | K: Ord | 跨 A/B，共享、有序、惰性，交并等价时偏左。 | present | exported | unspecified | SETS | ORDERED-KEY | SAFE-BPLUS |
| bplus.relation | `S::is_subset, is_disjoint` | K: Ord | 跨 A/B，不转移键。 | present | exported | unspecified | SETS | ORDERED-KEY | SAFE-BPLUS |
| bplus.compare | `M/S: Debug, PartialEq, Eq, PartialOrd, Ord, Hash` | 对应载荷能力 | 按内容而非分配器或树形计算。 | present | exported | unspecified | VALUE | ORDERED-KEY | SAFE-BPLUS |
| bplus.clear | `M/S::clear, Drop` | 基础 | 先置空，后清理；展开不保证余项均已析构。 | present | exported | unspecified | DROP | COLL-UNWIND | SAFE-BPLUS |
| bplus.thread | `M/S, IntoIter, SetIntoIter 的 Send / Sync` | 基础 | 载荷与 A 均需相应能力，移动拥有型迭代器也移动存储责任。 | present | exported | unspecified | VALUE,ITER | COLL-HANDLE | SAFE-BPLUS |
| bplus.borrow-thread | `Iter, Range, IterMut, RangeMut 的 Send / Sync` | 基础 | 共享游标按载荷 Sync；可变游标分别按载荷 Send、Sync。 | present | exported | unspecified | VALUE | ORDERED-RANGE | SAFE-BPLUS |
| bplus.index | `M: Index<&Q>` | panic-api, Q | 查不到时 panic；无可变键下标。 | present | exported | unspecified | PAN | COLL-ADAPTER | SAFE-BPLUS |
| bplus.convenience | `Entry::or_insert, or_insert_with; VacantEntry::insert` | panic-api | 仅空位调用构造回调，预留错 panic。 | present | exported | unspecified | PAN | COLL-ADAPTER | SAFE-BPLUS |
| bplus.or-default | `Entry::or_default` | panic-api, V: Default | 空位才求默认值。 | present | exported | unspecified | PAN | COLL-ADAPTER | SAFE-BPLUS |
| bplus.standard | `M/S: Extend` | panic-api, K: Ord | 无需默认分配器；失败前可已有提交。 | present | exported | unspecified | PAN | COLL-ADAPTER | SAFE-BPLUS |
| bplus.collect | `M/S: FromIterator` | panic-api, K: Ord, A: Default | 失败 panic，不返回恢复包。 | present | exported | unspecified | PAN | COLL-ADAPTER | SAFE-BPLUS |
| bplus.panic-split | `M/S::split_off` | panic-api, Q, A: Clone | 预留错 panic。 | present | exported | unspecified | PAN | ORDERED-REBUILD | SAFE-BPLUS |
| bplus.panic-append | `M/S::append` | panic-api, K: Ord | 允许跨分配器；预留错 panic。 | present | exported | unspecified | PAN | ORDERED-REBUILD | SAFE-BPLUS |
| bplus.off | `Index、Entry 便捷插入、FromIterator、Extend、split_off、append` | 未启用 panic-api | 保留显式 fallible 操作。 | present | not-exported | unspecified | PAN | COLL-ADAPTER | SAFE-BPLUS |
| bplus.off-diag | `diagnostic_structure 及诊断类型` | 未启用 diagnostics | 非默认导出。 | present | not-exported | unspecified | EXP | n/a | SAFE-BPLUS |
| bplus.thumb | `包的 lib 目标` | diagnostics, thumbv6m-none-eabi | AtomicUsize 无 fetch_add，报 E0599；同目标默认构建可过。 | present | compile-error | unspecified | DIAG,THUMB,THUMB-DIAG | n/a | SAFE-BPLUS |
| bplus.absent | `公开节点度数、可变 Set 迭代、自动排序、跨树转根` | 所有特性组合 | 布局是私有细节；有序批建不排序，append 重建不转根。 | absent | not-exported | n/a | EXP,SORT,REBUILD | n/a | n/a |
| bplus.structure | `M/S::diagnostic_structure, BPlusTreeStructure` | diagnostics，宿主 | 条目只数叶，内部另计孩子和容量。 | present | exported | unspecified | DIAG,RUN | ORDERED-RANGE | SAFE-BPLUS |
| bplus.events | `BPlusDiagnostics::reset, snapshot, BPlusDiagnosticsSnapshot` | diagnostics，宿主 | 静态计数器跟踪节点申请、释放、叶和内分裂、借、并、比较，不是单树事件。 | present | exported | unspecified | DIAG | ORDERED-RANGE | SAFE-BPLUS |
| bplus.probe | `M::diagnostic_search` | diagnostics | 未开放经典树的点查探针，路由测试不等于公开入口。 | absent | not-exported | n/a | EXP,DIAG | n/a | n/a |

## 证据

源码行号按 `344263e`。本机用 rustc 1.100.1 在 `0b31a08` 分包执行全特性测试，合计 79 项通过（含文档测试）。
`RUN` 只记录该测试集的运行结果，不代表每个泛型、功能组合、析构路径都实测。

**范围跳步仍待复核。** `da24e65` 上，违反全序的比较可使逻辑合法区间对应同叶反向槽位；共享 `nth` 和可变 `nth_back` 出现 debug 减法下溢。`344263e` 的 `iter/cursor.rs:249,277` 仍直接相减。常规回归与长度提示的检查均不能补足这两处的物理边界证明。未验证 release 越界、未确认 UB，也不作安全签收。见 [BPLUS-RANGE](../governance/open-issues.md)。

| evidence_id | source | kind | target | command | revision | result |
| --- | --- | --- | --- | --- | --- | --- |
| EXP | `crates/allocx-bplus/src/lib.rs:23,38` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| BASE | `crates/allocx-bplus/src/map.rs:97,160,709`；`crates/allocx-bplus/src/set.rs:82,142,531` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| VIEW | `crates/allocx-bplus/src/map.rs:238,267,339,368`；`crates/allocx-bplus/src/set.rs:224,256,266` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| PUT | `crates/allocx-bplus/src/map.rs:40,309`；`crates/allocx-bplus/src/set.rs:34,205` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| ENTRY | `crates/allocx-bplus/src/map.rs:285`；`crates/allocx-bplus/src/map/entry.rs:12,56,84,135,164,188` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| TAKE | `crates/allocx-bplus/src/map.rs:321,329`；`crates/allocx-bplus/src/set.rs:240,248` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| ITER | `crates/allocx-bplus/src/map.rs:378,398,682,691,700`；`crates/allocx-bplus/src/iter.rs:140,215`；`crates/allocx-bplus/src/iter/auxiliary.rs:11,56`；`crates/allocx-bplus/src/set.rs:276,513,522`；`crates/allocx-bplus/src/set/iter.rs:173,247` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| RANGE | `crates/allocx-bplus/src/map.rs:403,413`；`crates/allocx-bplus/src/iter.rs:282,441`；`crates/allocx-bplus/src/iter/cursor.rs:249,277`；`crates/allocx-bplus/src/set.rs:281`；`crates/allocx-bplus/src/set/iter.rs:211` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| CLONE | `crates/allocx-bplus/src/map.rs:105,425,457`；`crates/allocx-bplus/src/set.rs:291,308` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| STREAM | `crates/allocx-bplus/src/map.rs:136,200,210,223`；`crates/allocx-bplus/src/set.rs:118,170,180,193` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| SORT | `crates/allocx-bplus/src/map.rs:471`；`crates/allocx-bplus/src/set.rs:321`；`crates/allocx-bplus/src/build.rs:18,100` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| REBUILD | `crates/allocx-bplus/src/map.rs:506,542,562,578`；`crates/allocx-bplus/src/set.rs:335,349,360` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| FILTER | `crates/allocx-bplus/src/map.rs:633,646`；`crates/allocx-bplus/src/map/entry.rs:207`；`crates/allocx-bplus/src/set.rs:397,406,618` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| SETS | `crates/allocx-bplus/src/set.rs:420,465`；`crates/allocx-bplus/src/set/iter.rs:85` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| VALUE | `crates/allocx-bplus/src/map.rs:746,821`；`crates/allocx-bplus/src/set.rs:568`；`crates/allocx-bplus/src/iter.rs:209,275,435,575` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| DROP | `crates/allocx-bplus/src/map.rs:628,676`；`crates/allocx-bplus/src/set.rs:392` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| PAN | `crates/allocx-bplus/src/map.rs:608,619,719,730,808`；`crates/allocx-bplus/src/set.rs:372,383,541,552`；`crates/allocx-bplus/src/map/entry.rs:104,125,196` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| DIAG | `crates/allocx-bplus/src/diagnostics.rs:14,32,102,129`；`crates/allocx-bplus/src/map.rs:195`；`crates/allocx-bplus/src/set.rs:165` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| RUN | `crates/allocx-bplus/tests/apis.rs`；`crates/allocx-bplus/tests/auto_traits.rs`；`crates/allocx-bplus/tests/bplus.rs`；`crates/allocx-bplus/tests/rebuild.rs`；`crates/allocx-bplus/tests/route_trace.rs`；`crates/allocx-bplus/tests/sorted.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked --offline -j 4 -p allocx-bplus --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| THUMB | `crates/allocx-bplus/src/lib.rs:1` | compile | thumbv6m-none-eabi | `cargo check --locked --offline --target thumbv6m-none-eabi -p allocx-bplus` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| THUMB-DIAG | `crates/allocx-bplus/src/diagnostics.rs:102` | compile | thumbv6m-none-eabi | `cargo check --locked --offline --target thumbv6m-none-eabi -p allocx-bplus --features diagnostics` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | fail |

本页安全列如列出 `SAFE-BPLUS`，指[组件论证与缺口](../safety/ordered.md#SAFE-BPLUS)，不是单项安全签收。
