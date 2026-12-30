# `allocx-indexmap`：顺序由条目拥有

门面显式开启 `indexmap`；仅开启它不公开 `allocx::hash`。生产依赖 Core 和 Hash 的定宽
字节探测，不选全局分配器和散列种子。可选 `simd`（门面 `indexmap-simd`）与现有 Hash
共享定宽掩码；IndexMap/Set 不执行运行时探测，不承诺 AVX2/AVX-512 路径。裸机继续使用
标量。上游 [indexmap 2.15.0](https://docs.rs/crate/indexmap/2.15.0/source/) 是开发比较对象，
不是生产依赖或兼容性要求。

## 当前顺序与恢复契约

- 新键追加到当前顺序末尾。重复等价键保留原代表与秩，Map 交还未用的输入键和旧值，
  Set 交还未用输入。位置是当前的稠密秩，不是代次键；`get(&0usize)` 和 `get_at(0)`
  分别查整数键与首项。含歧义的 `map[n]`、可变键、默认 `remove` 均不提供。
- 保序删除移动后缀，并在目录中修正变动的秩。不能把槽位修补当作 O(1)：一般情况仍需读目录，
  工作量取决于目录与后缀的大小。非保序删除只需查明被删项和可能搬动的末项后以尾项补位。
  `PartialEq` 比映射或成员，`ordered_eq` 也比顺序。按秩 O(1)、活值遍历 O(n)；
  键查均匀散列时预计 O(1)，极端碰撞仍可扫描整个目录。
- 较大的目录删除倒数附近条目时，至多先定位 10 个后缀项、总计最多探测 16 组；要么所有
  槽都找到后才改写，要么完全回退。全目录路径逐 8 个 control 提取活槽，无论命中哪条路径
  都不调用用户 Hash/Eq，也不为每个值附加反向索引。这些是实现阈值，不是公开 ABI。
- 成功的预留保证接下来 k 个连续不同的新键，不保证任意删插混合序列。保证的总量是
  完整授权条目槽与去除墓碑后的目录接纳量的较小值。目录始终精确；默认让条目接受
  能被目录接纳的完整额外条目，`ExactOnly` 或单次 `ReservePolicy` 可限制。
  预留已足时不抬高、也不撤销原有授权。需要扩条目时，增长策略可按**清理后**的物理上限申请；
  未清墓碑不增加对外保证。例：目录 32 槽、D=4、原请求 17 项，每项 16 B，翻倍后受干净上限截断到 28 项，而不是
  24 项；把授权上限卡在 24 项时会被拒。精确申请 19 项仍可成功。不能把“少一份候选目录”说成
  “所有策略的条目请求都会更小”。
- 目录几何够用时，不为清除墓碑申请第二份目录；仅条目续签时沿用本次独占探测得到的空位。真增长先领候选精确目录，待最后一次条目续签成功再用当前前缀的缓存 hash 填秩。普通资源拒绝
  不改变原票、内容或可插入量，也不补一轮用户 Hash 来翻修目录。首个 `None` 停止
  流式追加；返回失败项和剩余迭代器，已替换值不重放。析构的 panic 与普通资源错误
  是不同边界，详见[安全说明](../safety/indexmap.md#SAFE-INDEXMAP)。

### 维护、事务与顺序

`compact_tombstones()` 返回清掉的标记数，零墓碑不扫描；它不退票，也不在查询或每次
删除时自动运行。一次重建需清理 control 并为每个存活项找新槽；全同 hash 时不能保证线性。
显式 `try_shrink_to(floor)` 与清理不同：缩小真实目录可能先占用一份候选目录，因而可能失败。
floor 以条目计，不为过大的 floor 扩容；失败不改两张原票、墓碑数量或可插入保证。

`try_entry` 命中直接借用值并保留输入代表，未命中先准备一个尾位，再由调用方构造值；
丢弃空位可以留下容量，但不添加条目。`get_full[_mut]` 和两种 `*_remove_full` 返回
`Ranked { rank, item }`。复合借用视图可实现 `Equivalent`，必须遵守等价查询与键向 builder
供给相同哈希输入的规则。按域克隆先为目标预留，按 rank 克隆并重新计算其 builder 的散列；
不照抄源票、墓碑或容量。

区间 drain 立即从 map 解绑全部被删项，无须额外分配；余下两段按原相对顺序保留。
保留谓词只借入键与可变值；若展开，已拒绝的项移除，未访问的项及当前项仍在。
不承诺撤销值修改或用户回调的外部副作用。拥有迭代器正常丢弃时析构所有剩余项；
即使借入迭代器跳过若干项只需常数步，拥有迭代器也不能逃避析构义务。

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| indexmap.serde | `IndexMapDeserializeSeed / IndexSetDeserializeSeed` | feature = "serde" | 本体按 rank 编码。Map 使用键值二元组序列而非对象；指定目标 builder 和分配器，重复键占原 rank；严格 seed 拒绝重复且不先覆盖。 | present | exported | unspecified | SERDE | COLL-ADAPTER | n/a |
| indexmap.identity | `with_hasher_in / get / get_at / get_at_mut / rank_of / try_insert / ordered_eq` | 基础 | 同一键只拥有一份，替换不改代表或秩。键查与位置查分开，哈希不一致不得影响内存安全。 | present | exported | experimental | SRC,TEST,MIRI | HASH-IDENTITY,CORE-RECOVERY | SAFE-INDEXMAP |
| indexmap.capacity | `try_reserve / try_reserve_with / try_insert_with / insertion_capacity / spare_insertions / storage_stats` | 基础 | 条目按实际票与目录可接纳量使用额外授权；两侧先准备后提交，释放用各自原请求。 | present | exported | experimental | SRC,TEST,MIRI,TREE,M32,LINK | CORE-RESIZE,C4,C5 | SAFE-INDEXMAP |
| indexmap.panic-capacity | `IndexMap/IndexSet::with_capacity_and_hasher_in / reserve` | panic-api | 用显式 S、A，无默认值、Hash 或 BuildHasher 约束。预留拒绝转 panic；沿用双块只提交一次的事务与已有顺序，不二次散列。 | present | exported | experimental | PAPI-ON,PAPI-RUN | COLL-ADAPTER,HASH-IDENTITY,CORE-RECOVERY | SAFE-INDEXMAP |
| indexmap.panic-additions-off | `IndexMap/IndexSet::with_capacity_and_hasher_in / reserve` | 未启用 panic-api | 保留 try 入口，包括不依赖 panic-api 的预备式 try_entry；不新增歧义下标或默认删除。 | present | not-exported | experimental | PAPI-OFF | COLL-ADAPTER | SAFE-INDEXMAP |
| indexmap.order | `shift_remove_at / swap_remove_at / shift_remove_key / swap_remove_key / swap_ranks / clear / pop_last / Iter / IterMut / IntoIter` | 基础 | 两种删除明确区分；rank 重排无用户回调。按值迭代接管剩余值和精确条目票。 | present | exported | experimental | SRC,TEST,MIRI,TREE,LINK | COLL-UNWIND,C7 | SAFE-INDEXMAP |
| indexmap.stream | `TryExtend / TryFromIterIn / Extend / FromIterator` | 标准两个适配需 `feature="panic-api"` | 保留成功前缀；默认构造只询问调用方选择的句柄/种子类型。 | present | exported | experimental | SRC,TEST,MIRI | COLL-STREAM,COLL-ADAPTER | SAFE-INDEXMAP |
| indexmap.set | `IndexSet / SetIter / SetIntoIter` | 基础 | 单位值 Map；秩和授权语义相同，键不提供可变借用。 | present | exported | experimental | SRC,TEST,MIRI,LINK | HASH-IDENTITY,CORE-RECOVERY | SAFE-INDEXMAP |
| indexmap.maintenance | `compact_tombstones / try_shrink_to[_fit]` | 基础 | 清墓碑不分配；缩票拒绝时不改变容量与秩。 | present | exported | experimental | RECENT,STRICT64,STRICT32 | CORE-RESIZE | SAFE-INDEXMAP |
| indexmap.projection | `Equivalent / Ranked / get_full / get_full_mut / shift_remove_full / swap_remove_full / Keys / Values / ValuesMut` | 基础 | 一次按键查找给出秩和投影，不提供可变键。 | present | exported | experimental | RECENT,STRICT64,STRICT32 | HASH-IDENTITY | SAFE-INDEXMAP |
| indexmap.prepared | `try_entry / Entry / OccupiedEntry / VacantEntry / IndexSet::try_replace` | 基础 | 预备失败返还输入，命中不领票；Vacant 插入无需再申请或散列。 | present | exported | experimental | RECENT,STRICT64,STRICT32 | CORE-RECOVERY | SAFE-INDEXMAP |
| indexmap.duplicate | `Default / try_clone / try_clone_in / try_clone_with_hasher_in` | 基础 | 使用所选类型的句柄；目标重新散列，失败清理已克隆前缀。 | present | exported | experimental | RECENT,STRICT64,STRICT32 | COLL-HANDLE | SAFE-INDEXMAP |
| indexmap.batch | `drain_all / drain_range / retain` | 基础 | 分离被移除段后再交接值或运行析构；不保证撤销谓词或 Drop 的副作用。 | present | exported | experimental | RECENT,STRICT64,STRICT32 | COLL-UNWIND | SAFE-INDEXMAP |
| indexmap.algebra | `IndexSet::intersection / difference / union / is_subset` | 基础 | 惰性借用、跨域查询，按左序，union 再补右侧独有成员，不以短集合替换左序。 | present | exported | experimental | RECENT,STRICT64,STRICT32 | HASH-IDENTITY | SAFE-INDEXMAP |
| indexmap.absent | `stable-key / arbitrary key mutation / sorting` | 全部 | 未实现这些能力，不把 rank 当可序列化的稳定身份。 | absent | not-exported | n/a | SRC | n/a | n/a |

| evidence_id | source | kind | target | command | revision | result |
| --- | --- | --- | --- | --- | --- | --- |
| PAPI-ON | `tests/traits-contract/examples/panic_surface.rs`；`scripts/check-panic-surface.py` | compile | x86_64-unknown-linux-gnu | `python3 scripts/check-panic-surface.py`（仅 indexmap + panic-api 的独立调用） | 0c1144969db0fb8a5b3da7dbac82a5cf4e50ac64 | pass |
| PAPI-OFF | `tests/traits-contract/examples/panic_surface.rs`；`scripts/check-panic-surface.py` | compile-fail | x86_64-unknown-linux-gnu | `python3 scripts/check-panic-surface.py`（仅 indexmap，逐调用核对 E0599） | 0c1144969db0fb8a5b3da7dbac82a5cf4e50ac64 | pass |
| PAPI-RUN | `crates/allocx-indexmap/tests/panic_api.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked --offline --all-features -p allocx-indexmap --test panic_api` | 0c1144969db0fb8a5b3da7dbac82a5cf4e50ac64 | pass |
| SRC | `crates/allocx-indexmap/src/lib.rs`；`crates/allocx-hash/src/grouped.rs` | source-only | 源码 | n/a | 24f4c2b | unknown |
| TEST | `crates/allocx-indexmap/tests/order.rs`；`crates/allocx-indexmap/tests/grants.rs`；`crates/allocx-indexmap/tests/transaction.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked --offline -p allocx-indexmap -p allocx-hash --all-features` | 24f4c2b | pass |
| MIRI | `crates/allocx-indexmap/tests/transaction.rs` | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked --offline -p allocx-indexmap --all-features --lib --tests` | 24f4c2b | pass |
| SERDE | `crates/allocx-indexmap/tests/serde_values.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx-indexmap --features serde --test serde_values` | 08681ecaeb7c | pass |
| TREE | `crates/allocx-indexmap/tests/transaction.rs`；`crates/allocx-indexmap/tests/grants.rs` | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS="-Zmiri-strict-provenance -Zmiri-tree-borrows" cargo +nightly miri test --locked --offline -p allocx-indexmap --all-features --test transaction --test grants` | 24f4c2b | pass |
| M32 | `crates/allocx-indexmap/tests/order.rs`；`crates/allocx-indexmap/tests/grants.rs` | miri | i686-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked --offline --target i686-unknown-linux-gnu -p allocx-indexmap --test order --test grants` | 24f4c2b | pass |
| LINK | `tests/no-alloc-link/src/main.rs`；`scripts/check-no-alloc-link.sh` | compile | x86_64-unknown-linux-gnu | `sh scripts/check-no-alloc-link.sh` | 24f4c2b | pass |
| RECENT | `crates/allocx-indexmap/tests/entry.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked --offline -p allocx-indexmap --no-default-features --all-features` | 9bae21728d965c121d9dedd93ec46259acba6aef | pass |
| STRICT64 | `crates/allocx-indexmap/tests/transaction.rs` | miri | x86_64-unknown-linux-gnu | `先跑 --lib，另逐一代入 TEST=entry、grants、order、ordered_panic、ordered_views、panic_api、serde_values、transaction；MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked --offline --target x86_64-unknown-linux-gnu -p allocx-indexmap --all-features --test $TEST` | 9bae21728d965c121d9dedd93ec46259acba6aef | pass |
| STRICT32 | `crates/allocx-indexmap/tests/transaction.rs` | miri | i686-unknown-linux-gnu | `先跑 --lib，另逐一代入 TEST=entry、grants、order、ordered_panic、ordered_views、panic_api、serde_values、transaction；MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked --offline --target i686-unknown-linux-gnu -p allocx-indexmap --all-features --test $TEST` | 9bae21728d965c121d9dedd93ec46259acba6aef | pass |

## 本次实现的证据范围

在上述 `9bae217` 的 x86_64 Linux 构建，使用零尺寸 HostSystem 与
`BuildHasherDefault<DefaultHasher>` 时，`IndexMap<u64,u64,_,_>` 与对应
`IndexSet<u64,_,_>` 各 96 B，与 `2ddb41b` 相同；共享及独占 Map 迭代器分别为
16 B，拥有迭代器为 48 B。这是对象尺寸，不含活票，也不是所有类型布局的承诺。

以 4,096 项、8,192 个目录槽的定向计数为例：真扩容在第二步被拒时，旧实现先重填
4,096 行，本次实现重填 0 行；这不表示不再申请或初始化候选目录。对末 2/10 项附近
删除，样本中目录写由 4,095 项降为 1/9 项，保序挪动条目的成本仍然存在。同样本的
中间删除两版仍各写 4,095 项。固定的 128 槽、111 个墓碑、单个存活项的封闭端点用例：
额外预留一项时不用签发第三份票，原目录票与已授权条目仍归同一端点。
这些是给定轨迹上的结构计数，不代替逐格计时比较。

## 空间和失败边界（Linux x86_64）

`indexmap_ops:ordered` 的 HostSystem 14→15 项增长，以 24 B 条目计算，增长前两票
合计 480 B，替换期间同时存活的客户请求达 1,440 B，提交后 960 B。这是按
HostSystem 已知替换流程复原的请求峰值，不是 allocator 保留量或 RSS。拒绝候选目录、
拒绝其后条目续签都退回原输入，仍有原 14 项、两张原票和 480 B 活请求。

真实 Buddy 五项实验中，精确策略的两块活请求/授权为 336/336 B，续签 1 次、
96 B 初始化记录换址搬移；默认有界授权为 240/272 B、零续签、零搬移。Slab
验证不足一条的余量不算容量，随后可同址续签并按新请求还票。Quota 独立限制访问字节
时，条目续签被拒导致准备好的目录退款，旧请求额度与访问额度均不变。不同机器/布局/预算
无需表现相同。计时配对和审计边界见[基准协议](../benchmarks/README.md#有序哈希-indexmap--indexset)。
