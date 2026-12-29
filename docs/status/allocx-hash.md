# `allocx-hash`：等价键、重建与预算

生产库，`no_std`，可直接依赖，默认特性为空。普通依赖：allocx-core。
[清单](../../crates/allocx-hash/Cargo.toml) 未禁止发布；不表示已发布或独立归档验证通过。
下表相对 [`allocx_hash`](../../crates/allocx-hash/src/lib.rs)；门面 `hash` 对应 `allocx::hash`。

`基础` 表示无额外叶包特性，不代表所有目标均已验证。
`M` 为 `HashMap<K,V,A,S,B,P>`，`T` 为 `HashSet<K,A,S,B,P>`。`A: Release`，`B: Backend<K>` 默认 Swiss，`P: BudgetPort<Rebuild>` 默认 Unmetered（下称 U）。`S` 无默认类型。

**不兼容迁移（下一破坏性发布）**：Map 和 Set 各移除三个固有构造方法。
旧的 `T::try_from_iter_in(input, a)` 需导入 `allocx_core::TryFromIterIn`；
`T::try_from_iter_with_hasher_in(input, s, a)` 改为
`let mut t = T::with_hasher_in(s, a); t.try_extend(&mut input)`；
`T::try_from_iter_with_budget_in(input, s, a, p)` 同理先用 `T::with_budget_in(s, a, p)`。
此处 `input` 为具名迭代器。两步写法在失败时不必装箱或搬回整张表；先重试
`e.into_value()`，再继续余流，不能重新消费原前缀。

`构` 指 `S: BuildHasher`，`写` 再需 `K: Hash + Eq`，`借` 为构加 `K: Borrow<Q>, Q: Hash + Eq + ?Sized`。`V` 约束只对 Map 生效。下列通用操作用于 Chained 时均沿用该后端的实验性限制。

适用条款：[collection-common](../spec/collection-common.md)、[hash](../spec/hash.md)。`safety = n/a` 表示本表未据此签收安全证明，不能用测试通过替代。

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| hash.serde | `Serialize, HashMapDeserializeSeed, HashSetDeserializeSeed` | serde | 写逻辑 map／序列，遍历顺序未指定；读显式携带 A/S/P，遇重建拒绝不泄漏计费。 | present | exported | unspecified | ADAPTER | HASH-IDENTITY | SAFE-HASH |
| hash.swiss | `Backend, Swiss` | 基础 | 选择为默认分组探测，所有 K 均可选；不代表任何 K 都能写入。Backend 被封闭。 | present | exported | unspecified | LIB | HASH-IDENTITY | SAFE-HASH |
| hash.simd | `Masks::read / empty 的 Block16 路径` | simd, x86_64, target_feature=sse2, 非 Miri | 静态 SSE2 精确掩码，读完整控制组；不调用切片分派或探测。 | present | not-exported | unspecified | SWISS,FIXED | HASH-IDENTITY | SAFE-HASH |
| hash.scalar | `Masks::read 的标量路径` | 其余组合 | 与 SIMD 路径同布局；启用 simd 不保证实际采用向量实现。 | present | not-exported | unspecified | SWISS,FIXEDARM | HASH-IDENTITY | SAFE-HASH |
| hash.chain | `TphtChained, ChainedMap, ChainedSet` | tpht-chained | 显式选择；只支持 u32、u64 的完整键，可能回扫整个池。 | present | exported | experimental | CHAIN,RUN | HASH-IDENTITY | SAFE-HASH |
| hash.geometry | `ChainedConfig<DENSE, SHORT>` | tpht-chained + diagnostics | 配置实验几何，TphtChained 为 true、false 组合。 | present | exported | experimental | CHAIN | HASH-IDENTITY | SAFE-HASH |
| hash.chain-off | `TphtChained, ChainedMap, ChainedSet` | 未启用 tpht-chained | 普通表仍使用 Swiss。 | present | not-exported | experimental | CHAIN | HASH-IDENTITY | SAFE-HASH |
| hash.config-off | `ChainedConfig` | tpht-chained、diagnostics 至少缺一 | 不导出几何配置名。 | present | not-exported | experimental | CHAIN | HASH-IDENTITY | SAFE-HASH |
| hash.new | `M/T::with_hasher_in` | 构, U | 持有给定 S 与 A，初始不申请。 | present | exported | unspecified | NEW | HASH-IDENTITY | SAFE-HASH |
| hash.new-default | `NewIn / TryDefaultIn / TryDefault` | U, S: BuildHasher + Default；默认句柄另需 A: Default | S 只默认构造一次，不要求 K: Hash/Eq、V: Default；空表无存储签发。计量端口仍必须显式传入。 | present | exported | unspecified | CAPDEFAULT,CAPMIRI | CORE-RECOVERY,HASH-IDENTITY | SAFE-HASH |
| hash.capacity | `M/T::try_with_capacity_and_hasher_in` | 构, U | 零请求无主块；失败 `BuildError<S,A>` 交回二者。 | present | exported | unspecified | NEW | HASH-CAPACITY | SAFE-HASH |
| hash.meter | `M/T::with_budget_in` | 构 | 空表绑定 S、A、P，尚无控制区费用。 | present | exported | unspecified | METER | HASH-REBUILD | SAFE-HASH |
| hash.meter-cap | `M/T::try_with_capacity_and_budget_in` | 构 | 初始只占控制区；失败 `BuildError<S,(A,P)>`，不是 RebuildError。 | present | exported | unspecified | METER,RUN | HASH-REBUILD | SAFE-HASH |
| hash.view | `M/T::allocator, hasher, len, is_empty, capacity, AllocatorAware` | 基础 | 无需散列键；返回借用或总项数保证，不是物理槽数。 | present | exported | unspecified | VIEW | HASH-CAPACITY | SAFE-HASH |
| hash.build | `M/T::with_hasher_in + try_extend` | 写, U | 给定 builder，表和余流留给调用方，返还失败项及原因。 | present | exported | unspecified | STREAM,RECOVERY | COLL-STREAM | SAFE-HASH |
| hash.build-default | `TryFromIterIn::try_from_iter_in, MapTryFromIterError, SetTryFromIterError` | 写, U, S: Default | 只默认一次 S，失败仍可恢复；不选安全种子。 | present | exported | unspecified | STREAM,RECOVERY | HASH-IDENTITY | SAFE-HASH |
| hash.from | `TryFromIterIn::try_from_iter` | 写, U, A/S: Default | 默认 trait 方法，无需 panic-api。 | present | exported | unspecified | STREAM | COLL-ADAPTER | SAFE-HASH |
| hash.build-meter | `M/T::with_budget_in + try_extend` | 写 | 显式 S、A、P；失败后调用方的表仍持端口和已提交控制区费用。 | present | exported | unspecified | STREAM,RECOVERY | COLL-STREAM,HASH-REBUILD | SAFE-HASH |
| hash.extend | `M/T::try_extend, TryExtend` | 写 | 输入逐项提交，PushError 交回拒绝项，可能在追加时重建。 | present | exported | unspecified | STREAM,RUN | COLL-STREAM,HASH-OP | SAFE-HASH |
| hash.clone-in | `M/T::try_clone_in, TryCloneIn` | 构, U, K: Clone + Hash, V/S: Clone | 另建于指定域，克隆后重算散列；ReserveError 不返目标句柄。 | present | exported | unspecified | COPY | COLL-HANDLE | SAFE-HASH |
| hash.clone | `M/T::try_clone, TryClone` | 构, U, K: Clone + Hash, V/S/A: Clone | 复制当前句柄，不要求共享原块。 | present | exported | unspecified | COPY | COLL-HANDLE | SAFE-HASH |
| hash.clone-meter | `M/T::try_clone_with_budget_in` | 构, K: Clone + Hash, V/S: Clone | 目标域与端口均显式；不复制源费用，失败只返原因。 | present | exported | unspecified | COPY | HASH-REBUILD | SAFE-HASH |
| hash.get | `M::get, get_key_value, contains_key; T::get, contains` | 借 | 只读实际存储的项，未命中 None 或 false。 | present | exported | unspecified | READ | HASH-OP | SAFE-HASH |
| hash.mut | `M::get_mut` | 借 | 只借值，不借可变键。 | present | exported | unspecified | READ | HASH-OP | SAFE-HASH |
| hash.many | `M/T::get_many, T::contains_many` | 借 | 数组按请求顺序，允许重复，空数组不散列，栈空间随 N 线性增长。 | present | exported | unspecified | READ | HASH-OP | SAFE-HASH |
| hash.disjoint | `M::try_get_disjoint_mut, DuplicateHit` | 借 | 先查完再按槽判重，二次比较量级；重复命中返 first/second 请求位置，不交出引用。 | present | exported | unspecified | BATCH,RUN | HASH-OP | SAFE-HASH |
| hash.take | `M::remove_entry, T::take` | 借 | 摘除后交还原键值对或原键，无新申请。 | present | exported | unspecified | REMOVE | HASH-OP | SAFE-HASH |
| hash.remove | `M/T::remove` | 借 | 丢弃原键，分别返回 `Option<V>` 或 bool。 | present | exported | unspecified | REMOVE | HASH-OP | SAFE-HASH |
| hash.insert | `M::try_insert, InsertOutcome, MapInsertError` | 写 | Inserted 或 Replaced；重复返 unused_key、old_value。错误用 into_inputs 取回原对。 | present | exported | unspecified | INSERT,RUN | HASH-OP | SAFE-HASH |
| hash.set-insert | `T::try_insert, SetInsertOutcome, SetInsertError` | 写 | 重复为 AlreadyPresent(输入键)，错误用 into_value 取回。 | present | exported | unspecified | INSERT | HASH-OP | SAFE-HASH |
| hash.entry | `M::try_entry, Entry, TryEntryError` | 写 | 占用时丢弃多余键；空位不提前申请，容量错误可 into_key。 | present | exported | unspecified | ENTRY | HASH-OP | SAFE-HASH |
| hash.modify | `Entry::key, and_modify` | 基础 | 仅占用时调用修改，已写值不回滚。 | present | exported | unspecified | ENTRY | HASH-OP | SAFE-HASH |
| hash.occupied | `OccupiedEntry::hasher, key, get, get_mut, into_mut, insert` | 基础 | 使用现存位置；替换仅返回旧值。 | present | exported | unspecified | ENTRY | HASH-OP | SAFE-HASH |
| hash.entry-take | `OccupiedEntry::remove_entry, remove` | 基础 | 分别交付键值对或仅值。 | present | exported | unspecified | ENTRY | HASH-OP | SAFE-HASH |
| hash.vacant | `VacantEntry::key, into_key` | 基础 | 借或取回未插入键。 | present | exported | unspecified | ENTRY | HASH-OP | SAFE-HASH |
| hash.entry-insert | `VacantEntry::try_insert` | 构, K: Hash | 成功借回 &mut V，错误携带 K、V。 | present | exported | unspecified | ENTRY | HASH-OP | SAFE-HASH |
| hash.reserve | `M/T::try_reserve, TryReserve` | 构, K: Hash | 检查 len+k，足够直接返回。错误经 ReserveError 报告，不要求 Eq。 | present | exported | unspecified | RESERVE,RUN | HASH-CAPACITY,HASH-REBUILD | SAFE-HASH |
| hash.shrink | `M/T::try_shrink_to_fit` | 构, K: Hash | 空表退块，非空也可能同几何重建，失败不换表。 | present | exported | unspecified | RESERVE | HASH-CAPACITY | SAFE-HASH |
| hash.detailed | `M/T::try_reserve_detailed, try_shrink_to_fit_detailed, RebuildError` | 构, K: Hash | Budget 保留本端口拒绝；布局和下游拒绝为 Reserve；reserve_error 会损失细节。 | present | exported | unspecified | RESERVE,BUDGET,RUN | HASH-REBUILD | SAFE-HASH |
| hash.clear | `M/T::clear` | 基础 | 正常保留主块，清理展开可能退块；已摘项不复活。 | present | exported | unspecified | VIEW,CLEAR,RUN | HASH-CAPACITY,COLL-UNWIND | SAFE-HASH |
| hash.iter | `M::iter, keys, values; T::iter; IntoIterator for &M / &T` | 基础 | 只读，无顺序保证；SetIter 投影键。 | present | exported | unspecified | ITER | HASH-OP | SAFE-HASH |
| hash.iter-mut | `M::iter_mut, values_mut, IntoIterator for &mut M` | 基础 | 独占借出互异值，不给可变键。 | present | exported | unspecified | ITER | HASH-OP | SAFE-HASH |
| hash.owned | `IntoIterator for M / T, IntoIter, SetIntoIter` | 基础 | 持表、A、P，不持 S；余项与控制区费用随块清理。 | present | exported | unspecified | ITER,BUDGET | HASH-REBUILD,COLL-UNWIND | SAFE-HASH |
| hash.filter | `M/T::retain, extract_if, ExtractIf, SetExtractIf` | 对应谓词 | 前者留真，后者惰性移出真；中断保留未访问项及已有值修改。 | present | exported | unspecified | FILTER | HASH-OP | SAFE-HASH |
| hash.sets | `T::intersection, union, difference, symmetric_difference` | 写 | 可跨分配器、builder、后端和端口；迭代惰性，交并等价时取左。 | present | exported | unspecified | SETS | HASH-IDENTITY | SAFE-HASH |
| hash.relation | `T::is_subset, is_disjoint` | 写 | 跨表共享判定，不转移键。 | present | exported | unspecified | SETS | HASH-IDENTITY | SAFE-HASH |
| hash.debug | `M/T: Debug` | K/V: Debug | 展示内容，不展示句柄或布局。 | present | exported | unspecified | VALUE | HASH-IDENTITY | SAFE-HASH |
| hash.equals | `M/T: PartialEq, Eq` | 写，V 具相应能力 | 按内容比较；允许跨分配器、builder、后端、端口。 | present | exported | unspecified | VALUE | HASH-IDENTITY | SAFE-HASH |
| hash.panic-insert | `M/T::insert` | panic-api, 写 | 资源失败 panic；成功仍返回 Outcome。 | present | exported | unspecified | PAN | COLL-ADAPTER | SAFE-HASH |
| hash.panic-entry | `Entry::or_insert, or_insert_with, or_default` | panic-api, 构, K: Hash | 闭包只在空位求值，or_default 另需 V: Default。 | present | exported | unspecified | PAN | COLL-ADAPTER | SAFE-HASH |
| hash.index | `M: Index<&Q>` | panic-api, 借 | 未命中 panic。 | present | exported | unspecified | PAN | COLL-ADAPTER | SAFE-HASH |
| hash.standard | `M/T: Extend` | panic-api, 写 | 可带端口，不要求默认句柄，失败 panic。 | present | exported | unspecified | PAN | COLL-ADAPTER | SAFE-HASH |
| hash.collect | `M/T: FromIterator` | panic-api, 写, U, A/S: Default | 默认句柄和 builder，失败不返恢复包。 | present | exported | unspecified | PAN | COLL-ADAPTER | SAFE-HASH |
| hash.off | `insert、Entry 便捷操作、Index、标准收集与追加` | 未启用 panic-api | 仍保留显式 try 操作。 | present | not-exported | unspecified | PAN | COLL-ADAPTER | SAFE-HASH |
| hash.panic-capacity | `M/T::with_capacity_and_hasher_in` | panic-api, 构, U | 以给定 S、A 构造空表，不另选种子。预留拒绝转 panic，不交回 builder 或句柄；显式预算构造仍用 try API。 | present | exported | unspecified | PAPI-ON,PAPI-RUN | COLL-ADAPTER,HASH-CAPACITY | SAFE-HASH |
| hash.panic-rebuild | `M/T::reserve / shrink_to_fit` | panic-api, 构, K: Hash | 沿用现有后端、预算端口和迁移承诺。预留或缩表重建拒绝转 panic，不补一次迁移或用户 Hash。 | present | exported | unspecified | PAPI-ON,PAPI-RUN | COLL-ADAPTER,HASH-CAPACITY,HASH-REBUILD | SAFE-HASH |
| hash.panic-entry-handles | `M::entry；VacantEntry::insert` | panic-api, M::entry 用写；空位插入用构, K: Hash | 准备同一个 Entry；空位插入复用已有位置、成功返 &mut V。准备或预留失败转 panic；OccupiedEntry::insert 仍是原地替换。 | present | exported | unspecified | PAPI-ON,PAPI-RUN | COLL-ADAPTER,HASH-OP | SAFE-HASH |
| hash.panic-additions-off | `M/T::with_capacity_and_hasher_in / reserve / shrink_to_fit；M::entry；VacantEntry::insert` | 未启用 panic-api | 原 try 入口和带重建原因的详细预留入口不变。 | present | not-exported | unspecified | PAPI-OFF | COLL-ADAPTER | SAFE-HASH |
| hash.structure | `M/T::diagnostics, Diagnostics` | diagnostics | 结构快照；Chained 可能全扫，累计溢出放置不等于当前溢出。 | present | exported | unspecified | DIAG | HASH-OBSERVE | SAFE-HASH |
| hash.probe | `M/T::probe, Probe` | diagnostics, 借 | 执行一次带计数的查询，不是对历史操作的采样。 | present | exported | unspecified | DIAG | HASH-OBSERVE | SAFE-HASH |
| hash.inspect | `M/T: Inspect, diag` | inspect-ext | 表根的扩展指标，不要求 A: Inspect 或 K: Hash；有扫描预算限制。 | present | exported | unspecified | INSPECT | HASH-OBSERVE | SAFE-HASH |
| hash.sample | `M/T::get_observed, LookupSamples::new` | inspect-ext, 借 | 显式每 k 次正常返回采样；k=0 构造 None，Map 与 Set 各有类型。 | present | exported | unspecified | SAMPLE | HASH-OBSERVE | SAFE-HASH |
| hash.events | `Inspect 的三项重建事件` | inspect-ext + diagnostic-events | 只在已有主块时记录替换事件，不是成功提交次数的同义词。 | present | exported | unspecified | EVENT | HASH-OBSERVE | SAFE-HASH |
| hash.disabled | `Inspect 重建事件状态` | 仅 inspect-ext，无 diagnostic-events | 显示 Disabled，不代表计数为零。 | present | exported | unspecified | EVENT | HASH-OBSERVE | SAFE-HASH |
| hash.chain-scan | `Inspect: HEADS, SPILLS, MARKED, LONGEST` | tpht-chained + inspect-ext | 前两项是现状；后两项共用受预算限制的扫描，不保证可用。 | present | exported | experimental | EVENT,CHAIN | HASH-OBSERVE | SAFE-HASH |
| hash.placements | `Inspect: PLACEMENTS` | tpht-chained + inspect-ext + diagnostics | 累计溢出放置，从最近重建或清空算起，饱和仅为下界；缺 diagnostics 时给 Disabled。 | present | exported | experimental | EVENT,CHAIN | HASH-OBSERVE | SAFE-HASH |
| hash.hidden | `表的 Inspect 与 LookupSamples` | 未启用 inspect-ext | 单独 diagnostics 或 diagnostic-events 不开放此入口。 | present | not-exported | unspecified | INSPECT,SAMPLE | HASH-OBSERVE | SAFE-HASH |
| hash.off-diag | `diagnostics, probe` | 未启用 diagnostics | 扩展观测接口也不能开启这两个直接方法。 | present | not-exported | unspecified | DIAG | HASH-OBSERVE | SAFE-HASH |
| hash.absent | `开放后端、预哈希 token、压缩键、增量迁移、两块重建` | 所有特性组合 | 当前同步重建按目标物理槽号选临时索引；未开放这些替代协议。 | absent | not-exported | n/a | LIB,REBUILD | HASH-REBUILD | n/a |
| hash.missing | `Clone, IndexMut, VacantEntry::insert, T::entry` | 所有特性组合 | 不以门面包装、try_insert 或 Map 入口替代这些直接实现。 | absent | not-exported | n/a | EXP,ENTRY,PAN | n/a | n/a |

## 证据

以下行号以各行 revision 为准。STREAM、REBUILD、INSPECT、SAMPLE、EVENT 按 `08a2057` 的新边界，
其余历史源码坐标按 `344263e`。本机用 rustc 1.100.1 在 `0b31a08` 分包执行全特性测试，合计 56 项通过（含文档测试）。
`RUN` 只记录该测试集的运行结果，不代表每个泛型、功能组合、析构路径都实测。

临时索引按目标最高物理槽号选宽：64 位下目标槽数不超过 65,536 时每活项 2 B，不超过 2³² 时 4 B，再大为一机器字；32 位在第二档直接用 `usize`。没有活项则不申请索引。

新构造路径由 `RECOVERY` 覆盖，包括重复键替换已提交、末项因重建预算被拒、释放并发占用后只重试末项。
这次迁移移除的是固有便利入口，不修改 COLL-STREAM 的迭代器位置、前缀或失败项归属。

重建测试在 `0b31a08` 使用只读快照访问器；与旧字段语法不同。测试覆盖的是指定的预算拒绝、槽号宽度和所有权用例，不是对最坏探测时间、各后端速度或性能达标的裁定。

| evidence_id | source | kind | target | command | revision | result |
| --- | --- | --- | --- | --- | --- | --- |
| CAPDEFAULT | `crates/allocx-hash/tests/default.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx-hash --test default` | 79ece54e220eabb845ed956b34fb6e850c2dc995 | pass |
| CAPMIRI | `crates/allocx-hash/tests/default.rs` | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked -p allocx-slotmap -p allocx-hash --test collect --test default` | 79ece54e220eabb845ed956b34fb6e850c2dc995 | pass |
| PAPI-ON | `tests/traits-contract/examples/panic_surface.rs`；`scripts/check-panic-surface.py` | compile | x86_64-unknown-linux-gnu | `python3 scripts/check-panic-surface.py`（仅 hash + panic-api 的独立调用） | 0c1144969db0fb8a5b3da7dbac82a5cf4e50ac64 | pass |
| PAPI-OFF | `tests/traits-contract/examples/panic_surface.rs`；`scripts/check-panic-surface.py` | compile-fail | x86_64-unknown-linux-gnu | `python3 scripts/check-panic-surface.py`（仅 hash，逐调用核对 E0599） | 0c1144969db0fb8a5b3da7dbac82a5cf4e50ac64 | pass |
| PAPI-RUN | `crates/allocx-hash/tests/panic_api.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked --offline --all-features -p allocx-hash --test panic_api` | 0c1144969db0fb8a5b3da7dbac82a5cf4e50ac64 | pass |
| ADAPTER | `crates/allocx/tests/serde_collections.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx --all-features --test serde_collections` | ebc8f0f6ad5842285b74cad7c56de95494f59c19 | pass |
| LIB | `crates/allocx-hash/src/lib.rs:1,91`；`crates/allocx-hash/src/backend.rs:11,23,61` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| EXP | `crates/allocx-hash/src/lib.rs:91,103,112` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| SWISS | `crates/allocx-hash/src/swiss.rs`；`crates/allocx-simd/src/lanes.rs` | source-only | 按接口行 | n/a | 5c31ee1400afcf1628b21586d3ed3fc2c810dc92 | unknown |
| FIXED | `crates/allocx-hash/src/invariants.rs`；`crates/allocx-simd/tests/contracts.rs`；`crates/allocx-simd/tests/protected.rs` | native | x86_64-unknown-linux-gnu，SSE2 | `cargo test --locked --release -p allocx-simd -p allocx-hash --all-features`，定宽掩码、同组候选顺序与保护页 | 5c31ee1400afcf1628b21586d3ed3fc2c810dc92 | pass |
| FIXEDARM | `crates/allocx-hash/src/invariants.rs`；`crates/allocx-simd/tests/contracts.rs` | emulated | aarch64-unknown-linux-gnu，QEMU | `cargo test --locked --release -p allocx-simd -p allocx-hash --all-features --target aarch64-unknown-linux-gnu --lib --tests`，Hash 走标量，定宽比较另测 NEON | 5c31ee1400afcf1628b21586d3ed3fc2c810dc92 | pass |
| CHAIN | `crates/allocx-hash/src/lib.rs:106,109`；`crates/allocx-hash/src/backend.rs:25,31,68`；`crates/allocx-hash/src/tpht.rs:65` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| NEW | `crates/allocx-hash/src/map.rs:98,106`；`crates/allocx-hash/src/set.rs:68,78` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| METER | `crates/allocx-hash/src/map.rs:182,193`；`crates/allocx-hash/src/set.rs:145,155` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| VIEW | `crates/allocx-hash/src/map.rs:212,233,238,576`；`crates/allocx-hash/src/set.rs:169,189,194,435` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| COPY | `crates/allocx-hash/src/map.rs:123,136,480,594`；`crates/allocx-hash/src/set.rs:92,104,323,453` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| STREAM | `crates/allocx-hash/src/map.rs:102,167,524,586,602`；`crates/allocx-hash/src/set.rs:72,120,328,435,451` | source-only | 按接口行 | n/a | 08a2057b01cac56a1754bb89e25c2e113009d908 | unknown |
| READ | `crates/allocx-hash/src/map.rs:335,346,354,362,370`；`crates/allocx-hash/src/set.rs:239,250,258,267` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| BATCH | `crates/allocx-hash/src/map.rs:414`；`crates/allocx-hash/src/storage.rs:579` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| REMOVE | `crates/allocx-hash/src/map.rs:426,436`；`crates/allocx-hash/src/set.rs:275,283` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| INSERT | `crates/allocx-hash/src/map.rs:27,78,510`；`crates/allocx-hash/src/set.rs:28,58,342` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| ENTRY | `crates/allocx-hash/src/map.rs:534`；`crates/allocx-hash/src/entry.rs:61,106,114,162,182,192,207,217` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| RESERVE | `crates/allocx-hash/src/map.rs:444,454,463,472`；`crates/allocx-hash/src/set.rs:291,299,307,315`；`crates/allocx-hash/src/storage.rs:36,132,637` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| BUDGET | `crates/allocx-hash/src/lib.rs:21`；`crates/allocx-hash/src/storage.rs:751,777,829` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| REBUILD | `crates/allocx-hash/src/plan.rs:49,95,115`；`crates/allocx-hash/src/storage.rs:381,672,729` | source-only | 按接口行 | n/a | 08a2057b01cac56a1754bb89e25c2e113009d908 | unknown |
| CLEAR | `crates/allocx-hash/src/storage.rs:216,836,840,915` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| ITER | `crates/allocx-hash/src/map.rs:243,248,639,650`；`crates/allocx-hash/src/set.rs:199,495,517`；`crates/allocx-hash/src/iter.rs:12,31,115,148` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| FILTER | `crates/allocx-hash/src/map.rs:269,281,672`；`crates/allocx-hash/src/set.rs:204,216,539` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| SETS | `crates/allocx-hash/src/set.rs:380,388,396,404,412,420` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| VALUE | `crates/allocx-hash/src/map.rs:691,699`；`crates/allocx-hash/src/set.rs:560,568` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| PAN | `crates/allocx-hash/src/map.rs:570,722,740,750`；`crates/allocx-hash/src/set.rs:429,590,600`；`crates/allocx-hash/src/entry.rs:123,133,148` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| DIAG | `crates/allocx-hash/src/lib.rs:103`；`crates/allocx-hash/src/backend.rs:43,168`；`crates/allocx-hash/src/map.rs:304,315`；`crates/allocx-hash/src/set.rs:222,232`；`crates/allocx-hash/src/storage.rs:880` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| INSPECT | `crates/allocx-hash/src/lib.rs:147`；`crates/allocx-hash/src/map.rs:153,732`；`crates/allocx-hash/src/set.rs:572`；`crates/allocx-hash/src/metrics.rs:57`；`crates/allocx-hash/src/storage.rs:888` | source-only | 按接口行 | n/a | 08a2057b01cac56a1754bb89e25c2e113009d908 | unknown |
| SAMPLE | `crates/allocx-hash/src/map.rs:747,758`；`crates/allocx-hash/src/set.rs:581`；`crates/allocx-hash/src/metrics.rs:107`；`crates/allocx-hash/src/storage.rs:869` | source-only | 按接口行 | n/a | 08a2057b01cac56a1754bb89e25c2e113009d908 | unknown |
| EVENT | `crates/allocx-hash/src/storage.rs:94,702,753,936,938,954`；`crates/allocx-hash/src/metrics.rs:20` | source-only | 按接口行 | n/a | 08a2057b01cac56a1754bb89e25c2e113009d908 | unknown |
| RECOVERY | `crates/allocx-hash/tests/rebuild_budget.rs`；`crates/allocx-hash/tests/ownership.rs`；`crates/allocx-hash/tests/semantics.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked --offline -j 4 -p allocx-hash --all-features` | 08a2057b01cac56a1754bb89e25c2e113009d908 | pass |
| RUN | `crates/allocx-hash/tests/boundaries.rs`；`crates/allocx-hash/tests/ownership.rs`；`crates/allocx-hash/tests/rebuild_budget.rs`；`crates/allocx-hash/tests/rehash.rs`；`crates/allocx-hash/tests/semantics.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked --offline -j 4 -p allocx-hash --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |

本页安全列如列出 `SAFE-HASH`，指[组件论证与缺口](../safety/hash.md#SAFE-HASH)，不是单项安全签收。
