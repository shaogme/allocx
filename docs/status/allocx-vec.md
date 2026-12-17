# `allocx-vec`：连续存储与区间交换

生产库，`no_std`，可直接依赖，默认特性为空。普通依赖：allocx-core、serde（可选）。
[清单](../../crates/allocx-vec/Cargo.toml) 未禁止发布；不表示已发布或独立归档验证通过。
下表相对 [`allocx_vec`](../../crates/allocx-vec/src/lib.rs)；门面 `vec` 对应 `allocx::vec`。

`基础` 表示无额外叶包特性，不代表所有目标均已验证。`A/B: Release` 表示分配器句柄；约束按各行补充。
未标类型的方法属于 `Vec<T,A>`；`T` 可为零尺寸。只有已初始化前缀可见。

适用条款：[collection-common](../spec/collection-common.md)、[sequence](../spec/sequence.md)。`safety = n/a` 表示本表未据此签收安全证明，不能用测试通过替代。

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| GRANT01 | `VecImpl / GrantedVec / Vec / Drain / IntoIter` | 授权要求 A: GrantEndpoint | [AX-1005](../decisions/AX-1005-live-grants.md) 候选：完整元素容量按 g，增长基数按请求，迭代保留协议；普通 Vec 仍为精确模式。 | present | exported | experimental | GRANT,GRANT-MIRI | SEQ-STORAGE | SAFE-VEC |
| GRANT02 | `try_with_capacity_limit_in / granted_len / requested_capacity / try_clone_granted_in` | 显式授权 | [AX-1005](../decisions/AX-1005-live-grants.md) 候选：初次字节上限不约束以后增长；目标也须支持授权。try_clone_in 仍复制到普通 Vec。 | present | exported | experimental | GRANT,GRANT-MIRI | SEQ-STORAGE | SAFE-VEC |
| vec.new | `new_in / NewIn, allocator / AllocatorAware, len, capacity, is_empty` | 基础 | 无申请空构造；观察不移交句柄。 | present | exported | unspecified | BASE | COLL-HANDLE | SAFE-VEC |
| vec.capacity | `try_with_capacity_in / TryWithCapacityIn` | 基础 | 按元素申请，失败 ReserveError 不返 A。 | present | exported | unspecified | BASE | SEQ-STORAGE | SAFE-VEC |
| vec.view | `as_slice, as_mut_slice, get, get_mut, first, last, Deref(Mut), Borrow(Mut)` | 基础 | 只借有效前缀；单下标 get 越界 None，切片索引可 panic。 | present | exported | unspecified | VIEW | SEQ-STORAGE | SAFE-VEC |
| vec.value | `PartialEq, Eq, Hash` | 基础 | 依元素相应能力；比较可跨分配器。 | present | exported | unspecified | VIEW | SEQ-STORAGE | SAFE-VEC |
| vec.reserve | `try_reserve / TryReserve, try_reserve_exact, try_reserve_with, Growth` | 基础 | Default、Exact、ThreeHalves 是单次增长选择；溢出或申请错误保留旧缓冲。 | present | exported | unspecified | CAP,RUN | SEQ-STORAGE | SAFE-VEC |
| vec.shrink | `try_shrink_to_fit` | 基础 | 以长度为目标；失败保原容量，空向量可退块。 | present | exported | unspecified | CAP | SEQ-STORAGE | SAFE-VEC |
| vec.push | `try_push / TryPush, PushError` | 基础 | 增长错误可取回原值。 | present | exported | unspecified | EDIT,RUN | SEQ-STORAGE | SAFE-VEC |
| vec.insert | `try_insert / TryInsertAt, InsertError, InsertErrorKind` | 基础 | 先位置再预留；两种错误都交回 T。 | present | exported | unspecified | EDIT | SEQ-STORAGE | SAFE-VEC |
| vec.copy | `try_extend_from_slice, try_insert_from_slice` | 基础 | T: Copy；借整片，一次预留，前者返回 ReserveError，后者还区分位置错误。 | present | exported | unspecified | EDIT | SEQ-STORAGE | SAFE-VEC |
| vec.remove | `pop, try_remove, try_swap_remove` | 基础 | 空或越界 None；末项、保序或换尾移出，不自动缩容。 | present | exported | unspecified | EDIT | SEQ-STORAGE | SAFE-VEC |
| vec.drain | `try_drain, Drain, RangeError` | 基础 | 非法区间报 InvalidBounds；成功独占借块，双端移出，不申请；遗忘可能漏余项。 | present | exported | unspecified | RANGE,RUN | SEQ-RANGE,COLL-UNWIND | SAFE-VEC |
| vec.splice | `try_splice, SpliceError` | 基础 | 用整只 `Vec<T,B>` 交换；区分 Range、Reserve、ExchangeReserve，出错双方不变。 | present | exported | unspecified | RANGE,RUN | SEQ-RANGE | SAFE-VEC |
| vec.trim | `truncate, clear` | 基础 | 从尾先减长度，后析构；不增长度，不释放缓冲。 | present | exported | unspecified | CLEAN | COLL-UNWIND | SAFE-VEC |
| vec.drop | `Vec, IntoIter, Drain` 字段析构 | 基础 | 不再显式实现 Drop。前两者展开仍有块清理，Drain 只借块；不保证余项全析构。 | present | exported | unspecified | CLEAN,RUN,MIRI-OLD,PT | COLL-UNWIND | SAFE-VEC |
| vec.build | `try_from_iter_in / TryFromIterIn, TryFromIterError, TryFromIterParts` | 基础 | 先按下界预留，初错 failed=None；途中为 Some(T)，保留部分 Vec 和尾流。 | present | exported | unspecified | STREAM,RUN | COLL-STREAM | SAFE-VEC |
| vec.default | `TryFromIterIn::try_from_iter` | 基础 | A: Default；同样可恢复。 | present | exported | unspecified | STREAM | COLL-ADAPTER | SAFE-VEC |
| vec.extend | `try_extend / TryExtend` | 基础 | 借迭代器，保留成功前缀，首错以 PushError 还值。 | present | exported | unspecified | STREAM | COLL-STREAM | SAFE-VEC |
| vec.clone-in | `try_clone_in / TryCloneIn` | 基础 | T: Clone；另建于 B，失败不返 B。 | present | exported | unspecified | COPY | COLL-HANDLE | SAFE-VEC |
| vec.clone | `try_clone / TryClone` | 基础 | 再需 A: Clone；不能推出目标域相同。 | present | exported | unspecified | COPY | COLL-HANDLE | SAFE-VEC |
| vec.clone-with | `try_clone_with_in, CloneBuildError` | 基础 | 回调可失败，不要求 T: Clone；分 Reserve 和 Element（位置、原因），不返已构造前缀。 | present | exported | unspecified | COPY | COLL-UNWIND | SAFE-VEC |
| vec.borrowed | `TryFromBorrowedIn<[T], &A> for Vec<T, &A>` | 基础 | T: Clone；A 可 ?Sized，错误含借用句柄。 | present | exported | unspecified | COPY | COLL-HANDLE | SAFE-VEC |
| vec.iter | `iter, IntoIterator for &Vec / &mut Vec` | 基础 | 走切片；iter_mut 由可变解引用取得。 | present | exported | unspecified | ITER | SEQ-STORAGE | SAFE-VEC |
| vec.owned | `IntoIterator for Vec, IntoIter` | 基础 | 双端、精确、融合，接管缓冲区和剩余值。 | present | exported | unspecified | ITER,CLEAN | COLL-UNWIND | SAFE-VEC |
| vec.convenience | `push, insert, drain` | panic-api | 对应错误转 panic；drain 的界限错误不分配。 | present | exported | unspecified | PAN | COLL-ADAPTER | SAFE-VEC |
| vec.collect | `FromIterator<T>` | panic-api | A: Default；失败不返回恢复包。 | present | exported | unspecified | PAN | COLL-ADAPTER | SAFE-VEC |
| vec.standard | `Extend<T>` | panic-api | 沿用 A，失败 panic，先前追加可能已生效。 | present | exported | unspecified | PAN | COLL-ADAPTER | SAFE-VEC |
| vec.off | `push, insert, drain, FromIterator, Extend` | 未启用 panic-api | 仍有对应可恢复入口。 | present | not-exported | unspecified | PAN | COLL-ADAPTER | SAFE-VEC |
| vec.serialize | `Serialize` | serde | T: Serialize；按序输出，错误来自序列化器。 | present | exported | unspecified | SER | SEQ-STORAGE | SAFE-VEC |
| vec.seed | `VecDeserializeSeed::new, DeserializeSeed` | serde | T: Deserialize；消费 A，错误转 serde 错误，不返失败项。 | present | exported | unspecified | SER | COLL-HANDLE | SAFE-VEC |
| vec.off-serde | `Serialize, VecDeserializeSeed` | 未启用 serde | panic-api 不开启 serde。 | present | not-exported | unspecified | SER | COLL-HANDLE | SAFE-VEC |
| vec.absent | `Clone, Deserialize, into_raw_parts, 惰性 splice` | 所有特性组合 | 独立复制、带句柄反序列化和即时交换有明确入口；没有这些本体协议。 | absent | not-exported | n/a | BASE,COPY,SER,RANGE | n/a | n/a |

## 证据

源码行号按 `8e6781e`。[AX-1004](../decisions/AX-1004-typed-prefix.md) 候选版本本机严格来源 Miri 0.1.0（995a63205e）通过 30 项，含泄漏检测。本机用 rustc 1.100.1 在 `0b31a08` 分包执行全特性测试，合计 29 项通过（含文档测试）。
`RUN` 只记录该测试集的运行结果，不代表每个泛型、功能组合、析构路径都实测。

旧实测 `da24e65` 的 `MIRI-OLD` 中，两例刻意触发析构 panic，断言通过但各有 24 B 的共享测试资源未回收，进程退出失败。不能据此前推为缓冲区未归还或已证 UB，也不能用原生回归覆盖该记录。切换使用借用标志的探针，并在 CI 加入同一严格来源命令；当时严格重跑 18 项均通过，未使用忽略泄漏的配置。见 [COLLECTION-PANIC](../governance/open-issues.md)。

| evidence_id | source | kind | target | command | revision | result |
| --- | --- | --- | --- | --- | --- | --- |
| GRANT | `crates/allocx/tests/live_block_grant.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx --all-features --test live_block_grant` | 45d479b73d98077020c9fc15f786caa680f1f0a5 | pass |
| GRANT-MIRI | `crates/allocx/tests/live_block_grant.rs` | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked -p allocx --all-features --test live_block_grant` | 45d479b73d98077020c9fc15f786caa680f1f0a5 | pass |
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

本页安全列如列出 `SAFE-VEC`，指[组件论证与缺口](../safety/sequence.md#SAFE-VEC)，不是单项安全签收。
