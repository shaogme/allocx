# `allocx-vec`：连续存储与区间交换

生产库，`no_std`，可直接依赖，默认特性为空。普通依赖：allocx-core、serde（可选）。
[清单](../../crates/allocx-vec/Cargo.toml) 未禁止发布；不表示已发布或独立归档验证通过。
下表相对 [`allocx_vec`](../../crates/allocx-vec/src/lib.rs)；门面 `vec` 对应 `allocx::vec`。

`基础` 表示无额外叶包特性，不代表所有目标均已验证。`A/B: Release` 表示分配器句柄；约束按各行补充。
未标类型的方法属于 `Vec<T,A>`；`T` 可为零尺寸。只有已初始化前缀可见。

适用条款：[collection-common](../spec/collection-common.md)、[sequence](../spec/sequence.md)。`safety = n/a` 表示本表未据此签收安全证明，不能用测试通过替代。

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| vec.literal | `try_vec!, vec!` | 基础；vec! 另需 panic-api | 列表先预留后求值；重复值只求值一次。显式 in 或从结果类型取得默认句柄。 | present | exported | unspecified | ADAPTER | COLL-ADAPTER | SAFE-VEC |
| GRANT01 | `Vec / Drain / IntoIter / Prefix` | A: Release | 同一前缀持有实际发放的唯一票；完整元素容量按 g，增长基数按请求。 | present | exported | experimental | PREFIX,PREFIX-MIRI | SEQ-STORAGE | SAFE-VEC |
| GRANT02 | `try_with_capacity_with_policy_in / allocation_request / requested_bytes / granted_bytes / requested_capacity / usable_capacity / spare_capacity` | 显式授权 | 只限制本次发放；逻辑容量、请求和字节授权分开。ZST 无请求、无授权。 | present | exported | experimental | PREFIX,PREFIX-MIRI | SEQ-STORAGE | SAFE-VEC |
| vec.transfer | `into_prefix / from_prefix / try_into_exact_only / into_unrestricted` | A: Release | 消费整个 owner 与实际句柄；无票或 r=g 方可包 ExactOnly，其他情况交回原向量；不泄露裸部件。 | present | exported | experimental | PREFIX,PREFIX-MIRI | SEQ-STORAGE,DOMAIN-ENDPOINT | SAFE-VEC |
| vec.new | `new_in / NewIn, allocator / AllocatorAware, len, is_empty` | 基础 | 无申请空构造，观察不移交句柄。 | present | exported | unspecified | PREFIX,PREFIX-MIRI | COLL-HANDLE | SAFE-VEC |
| vec.capacity | `try_with_capacity_in / TryWithCapacityIn` | 基础 | 已知元素数默认 Minimum + AllowExcess；失败不返 A。 | present | exported | unspecified | PREFIX,PREFIX-MIRI | SEQ-STORAGE | SAFE-VEC |
| vec.view | `as_slice, as_mut_slice, get, get_mut, first, last, Deref(Mut), Borrow(Mut)` | 基础 | 只借有效前缀；单下标 get 越界 None，切片索引可 panic。 | present | exported | unspecified | VIEW | SEQ-STORAGE | SAFE-VEC |
| vec.value | `PartialEq, Eq, Hash` | 基础 | 依元素相应能力；比较可跨分配器。 | present | exported | unspecified | VIEW | SEQ-STORAGE | SAFE-VEC |
| vec.reserve | `try_reserve / TryReserve, try_reserve_with, ReservePolicy, Growth, GrantPolicy` | 基础 | 默认 Doubling + AllowExcess；先检查长度、有无足够旧授权、增长布局，最后检查本次字节上限。拒绝不换代。 | present | exported | unspecified | PREFIX,PREFIX-MIRI | SEQ-STORAGE | SAFE-VEC |
| vec.shrink | `try_shrink_request / try_shrink_exact` | 基础 | 前者只减 r；后者成功则 r=g=len·s，已有活值进入余量时可能增加 r。空向量可退块；失败保全原票。 | present | exported | unspecified | PREFIX,PREFIX-MIRI | SEQ-STORAGE | SAFE-VEC |
| vec.push | `try_push / TryPush, try_push_reserved, PushError` | 基础 | 增长错误可取回原值；try_push_reserved 只尝试在当代票的空槽提交，满时原样还值、不签发。 | present | exported | unspecified | EDIT,RUN,RESERVED | SEQ-STORAGE | SAFE-VEC |
| vec.insert | `try_insert / TryInsertAt, InsertError, InsertErrorKind` | 基础 | 先位置再预留；两种错误都交回 T。 | present | exported | unspecified | EDIT | SEQ-STORAGE | SAFE-VEC |
| vec.copy | `try_extend_from_slice / try_insert_from_slice / 带 _with 策略的方法` | 基础 | T: Copy；插入先查位置，完整切片只需一次预留。 | present | exported | unspecified | PREFIX,PREFIX-MIRI | SEQ-STORAGE | SAFE-VEC |
| vec.remove | `pop, try_remove, try_swap_remove` | 基础 | 空或越界 None；末项、保序或换尾移出，不自动缩容。 | present | exported | unspecified | EDIT | SEQ-STORAGE | SAFE-VEC |
| vec.drain | `try_drain, Drain, RangeError` | 基础 | 非法区间报 InvalidBounds；成功独占借块，双端移出，不申请；遗忘可能漏余项。 | present | exported | unspecified | RANGE,RUN | SEQ-RANGE,COLL-UNWIND | SAFE-VEC |
| vec.splice | `try_exchange_range / try_exchange_range_with / ExchangeError / ExchangeSide` | 基础 | 即时跨域交换值，仅增长侧预留；区分 Range 和含 side、cause 的 Reserve。 | present | exported | unspecified | PREFIX,PREFIX-MIRI | SEQ-RANGE | SAFE-VEC |
| vec.trim | `truncate, clear` | 基础 | 从尾先减长度，后析构；不增长度，不释放缓冲。 | present | exported | unspecified | CLEAN | COLL-UNWIND | SAFE-VEC |
| vec.drop | `Vec, IntoIter, Drain` 字段析构 | 基础 | 不再显式实现 Drop。前两者展开仍有块清理，Drain 只借块；不保证余项全析构。 | present | exported | unspecified | CLEAN,RUN,MIRI-OLD,PT | COLL-UNWIND | SAFE-VEC |
| vec.build | `try_from_iter_in / TryFromIterIn, TryFromIterError, TryFromIterParts` | 基础 | 先按下界预留，初错 failed=None；途中为 Some(T)，保留部分 Vec 和尾流。 | present | exported | unspecified | STREAM,RUN | COLL-STREAM | SAFE-VEC |
| vec.default | `TryFromIterIn::try_from_iter` | 基础 | A: Default；同样可恢复。 | present | exported | unspecified | STREAM | COLL-ADAPTER | SAFE-VEC |
| vec.extend | `try_extend / TryExtend` | 基础 | 借迭代器，保留成功前缀，首错以 PushError 还值。 | present | exported | unspecified | STREAM | COLL-STREAM | SAFE-VEC |
| vec.clone-in | `try_clone_in / TryCloneIn` | 基础 | T: Clone；以 Minimum + AllowExcess 签发独立目标，不复制源授权。 | present | exported | unspecified | PREFIX,PREFIX-MIRI | COLL-HANDLE | SAFE-VEC |
| vec.clone | `try_clone / TryClone` | 基础 | 再需 A: Clone；不能推出目标域相同。 | present | exported | unspecified | COPY | COLL-HANDLE | SAFE-VEC |
| vec.clone-with | `try_clone_with_policy_in` | T: Clone | 按源 len 从零规划，维持普通克隆语义；策略独立于源原票。 | present | exported | unspecified | PREFIX,CAPMAP | COLL-UNWIND | SAFE-VEC |
| vec.map | `try_map_in / try_map_with_policy_in / TryMapIn / MapBuildError` | 基础 | 按目标 U 的布局一次预留，源逻辑序同数逐项调用；拒绝先于回调，元素失败带逻辑下标，清理目标前缀。 | present | exported | unspecified | CAPMAP,CAPMIRI | CORE-RECOVERY,COLL-UNWIND | SAFE-VEC |
| vec.borrowed | `TryFromBorrowedIn<[T], &A> for Vec<T, &A>` | 基础 | T: Clone；A 可 ?Sized，错误含借用句柄。 | present | exported | unspecified | COPY | COLL-HANDLE | SAFE-VEC |
| vec.iter | `iter, IntoIterator for &Vec / &mut Vec` | 基础 | 走切片；iter_mut 由可变解引用取得。 | present | exported | unspecified | ITER | SEQ-STORAGE | SAFE-VEC |
| vec.owned | `IntoIterator for Vec, IntoIter` | 基础 | 双端、精确、融合，接管缓冲区和剩余值。 | present | exported | unspecified | ITER,CLEAN | COLL-UNWIND | SAFE-VEC |
| vec.convenience | `push, insert, drain` | panic-api | 对应错误转 panic；drain 的界限错误不分配。 | present | exported | unspecified | PAN | COLL-ADAPTER | SAFE-VEC |
| vec.collect | `FromIterator<T>` | panic-api | A: Default；失败不返回恢复包。 | present | exported | unspecified | PAN | COLL-ADAPTER | SAFE-VEC |
| vec.standard | `Extend<T>` | panic-api | 沿用 A，失败 panic，先前追加可能已生效。 | present | exported | unspecified | PAN | COLL-ADAPTER | SAFE-VEC |
| vec.off | `push, insert, drain, FromIterator, Extend` | 未启用 panic-api | 仍有对应可恢复入口。 | present | not-exported | unspecified | PAN | COLL-ADAPTER | SAFE-VEC |
| vec.panic-capacity | `Vec::with_capacity_in / reserve` | panic-api | 用显式 A；单位为元素，沿用已知容量和增长的默认发放策略。预留拒绝转 panic，不续签第二次。 | present | exported | unspecified | PAPI-ON,PAPI-RUN | COLL-ADAPTER,SEQ-STORAGE | SAFE-VEC |
| vec.panic-slice | `Vec::extend_from_slice` | panic-api, T: Copy | 只委托一次切片追加；资源拒绝转 panic，不留下部分切片。 | present | exported | unspecified | PAPI-ON,PAPI-RUN | COLL-ADAPTER,SEQ-STORAGE | SAFE-VEC |
| vec.panic-shrink | `Vec::shrink_request / shrink_exact` | panic-api | 前者仍允许额外授权；后者成功使请求和授权精确对应活元素。换票拒绝转 panic，旧块仍可依原请求归还。 | present | exported | unspecified | PAPI-ON,PAPI-RUN | COLL-ADAPTER,SEQ-STORAGE | SAFE-VEC |
| vec.panic-additions-off | `Vec::with_capacity_in / reserve / extend_from_slice / shrink_request / shrink_exact` | 未启用 panic-api | try 版与显式 ReservePolicy 不受影响；不新增模糊的 shrink_to_fit。 | present | not-exported | unspecified | PAPI-OFF | COLL-ADAPTER | SAFE-VEC |
| vec.serialize | `Serialize` | serde | T: Serialize；按序输出，错误来自序列化器。 | present | exported | unspecified | SER | SEQ-STORAGE | SAFE-VEC |
| vec.seed | `VecDeserializeSeed::new, DeserializeSeed` | serde | T: Deserialize；消费 A，错误转 serde 错误，不返失败项。 | present | exported | unspecified | SER | COLL-HANDLE | SAFE-VEC |
| vec.off-serde | `Serialize, VecDeserializeSeed` | 未启用 serde | panic-api 不开启 serde。 | present | not-exported | unspecified | SER | COLL-HANDLE | SAFE-VEC |
| vec.absent | `Clone, Deserialize, into_raw_parts, 惰性 splice` | 所有特性组合 | 独立复制、带句柄反序列化和即时交换有明确入口；没有这些本体协议。 | absent | not-exported | n/a | BASE,COPY,SER,RANGE | n/a | n/a |

## 此候选的配对验证

实现 `c632bed` 与基线 `6a515ba` 在同一 Ryzen 9 7950X、Rust 1.100.1 release、CPU14 的单个排他窗内比较。先测基线对自身、候选对自身，再测直接配对；三种子各 16 对，每侧至少 10 ms，预热 100 ms。40 格自对照稳定。36 个端点、授权/增长和拒绝条件匹配的比较，其耗时比 95% 区间上界均低于 1.05。另 4 格比较不同默认策略，不计作同一策略的速度变化。

- 每批 128 次已预留 push 与 clear，u64 为 84.68 → 75.12 ns，24 B 值为 519.33 → 521.48 ns（比值上界 1.00791），64 B 对齐值为 508.01 → 508.08 ns。直接 Buddy 上两种同轨策略的最慢区间上界分别为 1.00656（精确）、1.00625（授权）。不同批量与其他端点不可由这些数字推算。
- 固定记录的 Buddy 审计对七个停止点和两种压力逐事件比对。3,072 B 的请求实际授权 4,096 B，128 → 129 → 170 不续签；171 成功时完整转移 4,080 B 活值，拒绝时原记录、顺序和 Q/E 收费不变。Slab 的 17 B 请求最多获得 25 B，不包括步长尾部。
- x86_64 的 Vec 在空大小、借用、动态端点下仍分别为 40、48、56 B，i686 编译对象对应 20、24、28 B。ReserveError 在两端均为 40 B，但 x86_64 对齐由 4 变为 8。这里没有保证公开 ABI，也没有对 i686 原生吞吐、RSS 或重建时的内部物理瞬时峰作结论。
- 混合测试消费者的 .text 增加 2,928 B（0.87%），含额外 ExactOnly 单态化。冻结版与计时版的指令、只读常量、重定位与各个加载段布局一致；已加载数据仅有三个 panic 行号字节不同。String 计时只含 `try_push_str`，不能推论 `try_push(char)`。

5,760 对原始样本的 SHA-256 是 `d6671cebeb46c68bc0f95c975af856c146ac947d38b54ac9f10ebfa3eceecdb0`。这些是所列条件下的本机候选证据，不是对其他工作负载的保证或对 AX-1005 的采用。

## 证据

源码行号按 `8e6781e`。[AX-1004](../decisions/AX-1004-typed-prefix.md) 候选版本本机严格来源 Miri 0.1.0（995a63205e）通过 30 项，含泄漏检测。本机用 rustc 1.100.1 在 `0b31a08` 分包执行全特性测试，合计 29 项通过（含文档测试）。
`RUN` 只记录该测试集的运行结果，不代表每个泛型、功能组合、析构路径都实测。

旧实测 `da24e65` 的 `MIRI-OLD` 中，两例刻意触发析构 panic，断言通过但各有 24 B 的共享测试资源未回收，进程退出失败。不能据此前推为缓冲区未归还或已证 UB，也不能用原生回归覆盖该记录。切换使用借用标志的探针，并在 CI 加入同一严格来源命令；当时严格重跑 18 项均通过，未使用忽略泄漏的配置。见 [COLLECTION-PANIC](../governance/open-issues.md)。

| evidence_id | source | kind | target | command | revision | result |
| --- | --- | --- | --- | --- | --- | --- |
| CAPMAP | `crates/allocx-vec/tests/vec.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx-vec --all-features --test vec` | 79ece54e220eabb845ed956b34fb6e850c2dc995 | pass |
| CAPMIRI | `crates/allocx-vec/tests/vec.rs` | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked -p allocx-vec --all-features --test vec --test ranges` | 79ece54e220eabb845ed956b34fb6e850c2dc995 | pass |
| PAPI-ON | `tests/traits-contract/examples/panic_surface.rs`；`scripts/check-panic-surface.py` | compile | x86_64-unknown-linux-gnu | `python3 scripts/check-panic-surface.py`（仅 vec + panic-api 的独立调用） | 0c1144969db0fb8a5b3da7dbac82a5cf4e50ac64 | pass |
| PAPI-OFF | `tests/traits-contract/examples/panic_surface.rs`；`scripts/check-panic-surface.py` | compile-fail | x86_64-unknown-linux-gnu | `python3 scripts/check-panic-surface.py`（仅 vec，逐调用核对 E0599） | 0c1144969db0fb8a5b3da7dbac82a5cf4e50ac64 | pass |
| PAPI-RUN | `crates/allocx-vec/tests/panic_api.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked --offline --all-features -p allocx-vec --test panic_api` | 0c1144969db0fb8a5b3da7dbac82a5cf4e50ac64 | pass |
| ADAPTER | `crates/allocx-vec/tests/literal.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx-vec --all-features --test literal` | ebc8f0f6ad5842285b74cad7c56de95494f59c19 | pass |
| PREFIX-MIRI | `crates/allocx-vec/tests/ranges.rs` | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked -p allocx-vec --all-features --test vec --test ranges` | c632bed4be2274efd2b5d69d38daa4af606d1ad7 | pass |
| PREFIX | `crates/allocx/tests/live_block_grant.rs`；`crates/allocx-core/tests/live_slot.rs`；`crates/allocx-vec/tests/ranges.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx-core -p allocx-vec -p allocx --all-features --test typed --test live_slot --test live_block_grant --test ranges --test vec` | c632bed4be2274efd2b5d69d38daa4af606d1ad7 | pass |
| GRANT | `crates/allocx/tests/live_block_grant.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx --all-features --test live_block_grant` | a50471c91be0725590a4f9ca13dee8e4f411c461 | pass |
| GRANT-MIRI | `crates/allocx/tests/live_block_grant.rs` | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked -p allocx --all-features --test live_block_grant` | a50471c91be0725590a4f9ca13dee8e4f411c461 | pass |
| BASE | crates/allocx-vec/src/lib.rs:55,77,193,200 | source-only | 按接口行 | n/a | 8e6781ef98aa9e1caf4b131a17338e723dc3c975 | unknown |
| VIEW | crates/allocx-vec/src/lib.rs:239,569,671 | source-only | 按接口行 | n/a | 8e6781ef98aa9e1caf4b131a17338e723dc3c975 | unknown |
| CAP | crates/allocx-vec/src/lib.rs:43,271,284,466 | source-only | 按接口行 | n/a | 8e6781ef98aa9e1caf4b131a17338e723dc3c975 | unknown |
| EDIT | crates/allocx-vec/src/lib.rs:322,335,351,369,390,395 | source-only | 按接口行 | n/a | 8e6781ef98aa9e1caf4b131a17338e723dc3c975 | unknown |
| RANGE | crates/allocx-vec/src/lib.rs:405,433; crates/allocx-vec/src/range.rs:10,31,56 | source-only | 按接口行 | n/a | 8e6781ef98aa9e1caf4b131a17338e723dc3c975 | unknown |
| CLEAN | crates/allocx-vec/src/lib.rs:456; crates/allocx-core/src/prefix.rs:200,346,381,420 | source-only | 按接口行 | n/a | 8e6781ef98aa9e1caf4b131a17338e723dc3c975 | unknown |
| STREAM | crates/allocx-vec/src/lib.rs:60,135,157,474 | source-only | 按接口行 | n/a | 8e6781ef98aa9e1caf4b131a17338e723dc3c975 | unknown |
| COPY | crates/allocx-vec/src/lib.rs:88,178,482,502,527 | source-only | 按接口行 | n/a | 8e6781ef98aa9e1caf4b131a17338e723dc3c975 | unknown |
| ITER | crates/allocx-vec/src/lib.rs:548,687,696,705; crates/allocx-vec/src/range.rs:89 | source-only | 按接口行 | n/a | 8e6781ef98aa9e1caf4b131a17338e723dc3c975 | unknown |
| PAN | crates/allocx-vec/src/lib.rs:164,171,421,554,562 | source-only | 按接口行 | n/a | 8e6781ef98aa9e1caf4b131a17338e723dc3c975 | unknown |
| SER | crates/allocx-vec/src/lib.rs:66,584,595,640 | source-only | 按接口行 | n/a | 8e6781ef98aa9e1caf4b131a17338e723dc3c975 | unknown |
| PT | crates/allocx-vec/tests/vec.rs; crates/allocx-vec/tests/ranges.rs | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked -p allocx-vec --all-features --test vec --test ranges` | 8e6781ef98aa9e1caf4b131a17338e723dc3c975 | pass |
| RUN | `crates/allocx-vec/tests/ranges.rs`；`crates/allocx-vec/tests/vec.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked --offline -j 4 -p allocx-vec --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| MIRI-OLD | `crates/allocx-vec/tests/vec.rs:479,533` | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --offline --locked -p allocx-vec --all-features --test vec` | da24e653068566af1e054639124b410814bfefe0 | fail |
| RESERVED | `crates/allocx-vec/tests/vec.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked --all-features -p allocx-vec --test vec reserved_push` | a9319b993faabfdb745874b642167a0227fbb387 | pass |

本页安全列如列出 `SAFE-VEC`，指[组件论证与缺口](../safety/sequence.md#SAFE-VEC)，不是单项安全签收。
