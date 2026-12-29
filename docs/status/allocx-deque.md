# `allocx-deque`：环形队列与链表

生产库，`no_std`，可直接依赖，默认特性为空。普通依赖：allocx-core。
[清单](../../crates/allocx-deque/Cargo.toml) 未禁止发布；不表示已发布或独立归档验证通过。
下表相对 [`allocx_deque`](../../crates/allocx-deque/src/lib.rs)；门面 `deque` 对应 `allocx::deque`。

`基础` 表示无额外叶包特性，不代表所有目标均已验证。`A/B: Release` 表示分配器句柄；约束按各行补充。
`D` 为 `VecDeque<T,A>`，`L` 为 `LinkedList<T,A>`，`U` 为 `CursorMut`。两种序列共用错误和流式协议，不共用存储转接能力。

适用条款：[collection-common](../spec/collection-common.md)、[sequence](../spec/sequence.md)、[list](../spec/list.md)。`safety = n/a` 表示本表未据此签收安全证明，不能用测试通过替代。

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| deque.serde | `Serialize, VecDequeDeserializeSeed, LinkedListDeserializeSeed` | serde | 按照队首至队尾传输逻辑序列，读回逐项 try_push_back。环可绕回，不要求重新连续化。 | present | exported | unspecified | ADAPTER | COLL-HANDLE | SAFE-DEQUE |
| deque.new | `D/L::new_in, NewIn, AllocatorAware, allocator, len, is_empty` | 基础 | 空构造持 A，不申请队列缓冲或链表哨兵。 | present | exported | unspecified | BASE | COLL-HANDLE | SAFE-DEQUE |
| deque.cap | `D::usable_capacity, try_with_capacity_in / TryWithCapacityIn` | 基础 | 按元素容量申请，失败给 ReserveError，不返 A。 | present | exported | unspecified | RING,APPEND | SEQ-STORAGE | SAFE-DEQUE |
| deque.policy | `D::try_with_capacity_with_policy_in, D::try_reserve_with` | 基础 | 传入的两项策略只作用于新的票；可用容量已足时不重签。 | present | exported | unspecified | GRANT | SEQ-RING | SAFE-DEQUE |
| deque.grant | `D::allocation_request, requested_bytes, requested_capacity, granted_bytes, spare_capacity` | 基础 | 分开观察原布局、授权及元素容量；不暴露未初始化值。 | present | exported | unspecified | GRANT | SEQ-RING | SAFE-DEQUE |
| deque.reserve | `D::try_reserve / TryReserve` | 基础 | 失败保持环；无增长需求不强制连续化。 | present | exported | unspecified | RING,GRANT,GRANT-MIRI | SEQ-RING | SAFE-DEQUE |
| deque.ends | `D/L::try_push_front, try_push_back / TryPushFront, TryPushBack` | 基础 | 增长环或申请节点；失败以 PushError 交回输入。 | present | exported | unspecified | ENDS | SEQ-STORAGE,LIST-NODE | SAFE-DEQUE |
| deque.pop | `D/L::pop_front, pop_back` | 基础 | 空为 None；成功移出 T，链表另归还节点。 | present | exported | unspecified | ENDS | SEQ-STORAGE,LIST-NODE | SAFE-DEQUE |
| deque.get | `D::get, get_mut` | 基础 | 逻辑下标，越界 None。 | present | exported | unspecified | RING | SEQ-RING | SAFE-DEQUE |
| deque.insert | `D::try_insert / TryInsertAt, InsertError, InsertErrorKind` | 基础 | 先查位置，再预留，失败保留输入值。 | present | exported | unspecified | RING | SEQ-STORAGE | SAFE-DEQUE |
| deque.extract | `D::remove` | 基础 | 越界 None，命中移出并补洞。 | present | exported | unspecified | RING | SEQ-RING | SAFE-DEQUE |
| deque.linear | `D::make_contiguous` | 基础 | 原地合并活段，返回按逻辑顺序排列的独占切片。 | present | exported | unspecified | RING,RUN | SEQ-RING | SAFE-DEQUE |
| deque.list-view | `L::front, front_mut, back, back_mut` | 基础 | 只借首尾载荷，空为 None。 | present | exported | unspecified | ENDS | LIST-NODE | SAFE-DEQUE |
| deque.clone-in | `D/L::try_clone_in / TryCloneIn` | 基础 | T: Clone；在 B 中重建，链表逐节点复制，失败不返 B。 | present | exported | unspecified | COPY | COLL-HANDLE | SAFE-DEQUE |
| deque.map | `D::try_map_in / try_map_with_policy_in / TryMapIn / MapBuildError` | 基础，仅 VecDeque | 按绕回后的逻辑序读取；先完整预留目标，提交尾槽不再签发。普通 clone 保留 exact；新映射默认 known。 | present | exported | unspecified | CAPMAP,CAPMIRI | CORE-RECOVERY,COLL-UNWIND | SAFE-DEQUE |
| deque.clone | `D/L::try_clone / TryClone` | 基础 | 再需 A: Clone，不承诺同域。 | present | exported | unspecified | COPY | COLL-HANDLE | SAFE-DEQUE |
| deque.build | `D/L::try_from_iter_in / TryFromIterIn, VecDequeTryFromIterError, LinkedListTryFromIterError` | 基础 | 无下界预留，返回部分序列、已取失败项和尾流。 | present | exported | unspecified | STREAM,RUN | COLL-STREAM | SAFE-DEQUE |
| deque.default | `TryFromIterIn::try_from_iter` | 基础 | 再需 A: Default；错误仍可恢复。 | present | exported | unspecified | STREAM | COLL-ADAPTER | SAFE-DEQUE |
| deque.extend | `D/L::try_extend / TryExtend` | 基础 | 按输入顺序逐项尾入，保留成功项，拒绝项后是剩余迭代器。 | present | exported | unspecified | STREAM | COLL-STREAM | SAFE-DEQUE |
| deque.ring-ref | `D::iter, iter_mut, IntoIterator for &D / &mut D` | 基础 | 双端、融合、精确；Iter 带 A，IterMut 不带 A。 | present | exported | unspecified | ITER | SEQ-RING | SAFE-DEQUE |
| deque.list-ref | `L::iter, iter_mut, IntoIterator for &L / &mut L` | 基础 | LinkedListIter 和 LinkedListIterMut 均带 A，交出共享或互异的独占借用。 | present | exported | unspecified | ITER | LIST-NODE | SAFE-DEQUE |
| deque.consume | `IntoIterator for D / L, IntoIter, LinkedListIntoIter` | 基础 | 持原环或链，双端、融合、精确；提前正常丢弃清余项。 | present | exported | unspecified | ITER | COLL-UNWIND | SAFE-DEQUE |
| deque.drop-ring | `D::clear, Drop` | 基础 | 先缩短再析构。clear 保留容量，最终析构由缓冲区退块。 | present | exported | unspecified | DROP | COLL-UNWIND | SAFE-DEQUE |
| deque.drop-list | `L::clear, Drop` | 基础 | 摘下节点后析构，guard 负责当前块；clear 展开余链仍归表，整表 Drop 展开可能漏余链。 | present | exported | unspecified | DROP | LIST-NODE,COLL-UNWIND | SAFE-DEQUE |
| deque.cursor | `L::cursor_front_mut, cursor_back_mut, cursor_at_mut` | 基础 | 独占间隙，端点常数时间，中间从较近端定位；越界 None。 | present | exported | unspecified | CUR | LIST-CURSOR | SAFE-DEQUE |
| deque.move | `U::index, move_next, move_prev, peek_next, peek_prev, peek_next_mut, peek_prev_mut` | 基础 | 不越端回绕；移动失败 false，缺邻居 None，借用不转交节点。 | present | exported | unspecified | CUR | LIST-CURSOR | SAFE-DEQUE |
| deque.edit | `U::try_insert, remove_prev, remove_next` | 基础 | 插入错还值；成功下标加一。取左邻减一，取右邻不变。 | present | exported | unspecified | CUR | LIST-CURSOR | SAFE-DEQUE |
| deque.append | `L::try_append, try_splice, try_splice_range` | A、B 均为 DomainMember | 整表至尾、整表至间隙或源半开段；非空须请求相等且同根，合法空段免动态同根。 | present | exported | unspecified | XFER,RUN | LIST-TRANSFER | SAFE-DEQUE |
| deque.splice | `U::try_splice` | A、B 均为 DomainMember | 把整个来源接到缓存间隙并越过；失败保持游标与两表。 | present | exported | unspecified | XFER,RUN | LIST-CURSOR,LIST-TRANSFER | SAFE-DEQUE |
| deque.error | `TransferError` | 基础 | 按 DestinationOutOfBounds、InvalidSourceRange、合法空成功、CapacityOverflow、RequestMismatch、DomainUnproven 依序判定。 | present | exported | unspecified | XFER | LIST-TRANSFER | SAFE-DEQUE |
| deque.thread | `Send, Sync` | 基础 | 容器按 T、A 对应能力；共享链迭代跨线程需二者 Sync。U 和环 IterMut 不能照搬容器界。 | present | exported | unspecified | THREAD | COLL-HANDLE | SAFE-DEQUE |
| deque.push | `D::push_front, push_back` | panic-api | 资源错 panic，不返失败项。 | present | exported | unspecified | PAN | COLL-ADAPTER | SAFE-DEQUE |
| deque.from | `D/L: FromIterator<T>` | panic-api | A: Default，失败 panic。 | present | exported | unspecified | PAN | COLL-ADAPTER | SAFE-DEQUE |
| deque.standard | `D/L: Extend<T>` | panic-api | 不要求 A 默认值，失败 panic，前缀可保留。 | present | exported | unspecified | PAN | COLL-ADAPTER | SAFE-DEQUE |
| deque.off | `D::push_front, push_back, D/L: FromIterator, Extend` | 未启用 panic-api | 只提供相应 try 入口。 | present | not-exported | unspecified | PAN | COLL-ADAPTER | SAFE-DEQUE |
| deque.panic-ring | `VecDeque::with_capacity_in / reserve / insert` | panic-api | 沿用原环的增长与绕回处理。先判插入下标，越界或预留失败转 panic，不返输入；拒绝不改变环序。 | present | exported | unspecified | PAPI-ON,PAPI-RUN | COLL-ADAPTER,SEQ-RING | SAFE-DEQUE |
| deque.panic-list | `LinkedList::push_front / push_back；CursorMut::insert` | panic-api | 一次申请节点；成功遵循原首尾及游标间隙语义。资源拒绝转 panic，游标位置和顺序不变。 | present | exported | unspecified | PAPI-ON,PAPI-RUN | COLL-ADAPTER,LIST-NODE,LIST-CURSOR | SAFE-DEQUE |
| deque.panic-additions-off | `VecDeque::with_capacity_in / reserve / insert；LinkedList::push_front / push_back；CursorMut::insert` | 未启用 panic-api | try 版、同域转接和缺项返回 None 的接口不变。 | present | not-exported | unspecified | PAPI-OFF | COLL-ADAPTER | SAFE-DEQUE |
| deque.no-ring | `D::drain, splice, as_slices, split_off` | 所有特性组合 | 公开连续化不等于直接借出两段，也不提供区间转交。 | absent | not-exported | n/a | BASE,RING | n/a | n/a |
| deque.no-list | `L::push_front, push_back, 裸节点、异根非空转接` | 所有特性组合 | 链表无这两个 panic 快捷入口；普通 Release 不授权接管节点。 | absent | not-exported | n/a | BASE,XFER | LIST-TRANSFER | n/a |
| deque.ring-policy | `D::try_push_back_with, try_push_front_with, try_insert_with, try_extend_with` | 基础 | 策略只作用于本次签发；位置先验，单项拒绝返值，流式保留前缀。 | present | exported | experimental | APPEND | SEQ-RING,COLL-STREAM | SAFE-DEQUE |
| deque.ring-slice | `D::try_extend_from_slice, try_extend_from_slice_with` | T: Copy | 一次预留，按空闲环尾一至两段写完才提交长度。可用容量已足不连续化；拒绝整片未写。 | present | exported | experimental | APPEND | SEQ-RING | SAFE-DEQUE |

## 证据

环形队列的普通入口仍为精确签发；显式策略允许余量。绕回按实际授权的完整元素数取模。无需增长的预留不改形；增长失败保留原头部、取模和当前票。
本组件用 `usable_capacity()` 表示可用容量，不保留 `capacity()` 别名。它描述当代授权，不是已初始化长度、归还布局或底层占用。策略类型可经 `allocx_core::typed::ReservePolicy` 或门面 `allocx::core::typed::ReservePolicy` 使用。

源码行号按 `344263e`。本机用 rustc 1.100.1 在 `0b31a08` 分包执行全特性测试，合计 35 项通过（含文档测试）。
`RUN` 只记录该测试集的运行结果，不代表每个泛型、功能组合、析构路径都实测。

同一上游的两个独立 `Domain` 根仍可能转接失败；`DomainUnproven` 只说明证明未成立。合法空段免运行时同根，不免除两端的类型要求。

| evidence_id | source | kind | target | command | revision | result |
| --- | --- | --- | --- | --- | --- | --- |
| CAPMAP | `crates/allocx-deque/tests/map_in.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked --workspace --all-features` | 79ece54e220eabb845ed956b34fb6e850c2dc995 | pass |
| CAPMIRI | `crates/allocx-deque/tests/map_in.rs` | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked -p allocx-thinvec -p allocx-deque --test map_in` | 79ece54e220eabb845ed956b34fb6e850c2dc995 | pass |
| PAPI-ON | `tests/traits-contract/examples/panic_surface.rs`；`scripts/check-panic-surface.py` | compile | x86_64-unknown-linux-gnu | `python3 scripts/check-panic-surface.py`（仅 deque + panic-api 的独立调用） | 0c1144969db0fb8a5b3da7dbac82a5cf4e50ac64 | pass |
| PAPI-OFF | `tests/traits-contract/examples/panic_surface.rs`；`scripts/check-panic-surface.py` | compile-fail | x86_64-unknown-linux-gnu | `python3 scripts/check-panic-surface.py`（仅 deque，逐调用核对 E0599） | 0c1144969db0fb8a5b3da7dbac82a5cf4e50ac64 | pass |
| PAPI-RUN | `crates/allocx-deque/tests/panic_api.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked --offline --all-features -p allocx-deque --test panic_api` | 0c1144969db0fb8a5b3da7dbac82a5cf4e50ac64 | pass |
| ADAPTER | `crates/allocx/tests/serde_collections.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx --all-features --test serde_collections` | ebc8f0f6ad5842285b74cad7c56de95494f59c19 | pass |
| BASE | `crates/allocx-deque/src/lib.rs:23,25,30`；`crates/allocx-deque/src/vec_deque.rs:165`；`crates/allocx-deque/src/linked_list.rs:525` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| RING | `crates/allocx-deque/src/vec_deque.rs:174,204,316,338,397,449` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| ENDS | `crates/allocx-deque/src/vec_deque.rs:229,251,280,301`；`crates/allocx-deque/src/linked_list.rs:591,601,611,632` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| COPY | `crates/allocx-deque/src/vec_deque.rs:506,527`；`crates/allocx-deque/src/linked_list.rs:659,680` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| STREAM | `crates/allocx-deque/src/vec_deque.rs:107,148,157`；`crates/allocx-deque/src/linked_list.rs:467,508,517`；`crates/allocx-core/src/capabilities.rs:157` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| ITER | `crates/allocx-deque/src/vec_deque.rs:598,607,637,669,701`；`crates/allocx-deque/src/linked_list.rs:639,649,942,974,1020` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| DROP | `crates/allocx-deque/src/vec_deque.rs:536,559`；`crates/allocx-deque/src/linked_list.rs:402,689,918` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| CUR | `crates/allocx-deque/src/linked_list.rs:570,583,712,742,773,809,819` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| XFER | `crates/allocx-deque/src/linked_list.rs:43,170,290,325,336,351,875`；`crates/allocx-core/src/domain.rs:117` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| THREAD | `crates/allocx-deque/src/vec_deque.rs:587`；`crates/allocx-deque/src/linked_list.rs:134,1068`；`crates/allocx-core/src/ownership.rs:88` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| PAN | `crates/allocx-deque/src/vec_deque.rs:130,138,542`；`crates/allocx-deque/src/linked_list.rs:490,498` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| RUN | `crates/allocx-deque/tests/deque.rs`；`crates/allocx-deque/tests/iterators.rs`；`crates/allocx-deque/tests/transfer.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked --offline -j 4 -p allocx-deque --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| GRANT | `crates/allocx-deque/tests/grant_policy.rs` | native | x86_64-unknown-linux-gnu | `cargo test -p allocx-deque --all-features --test grant_policy` | c632bed4be2274efd2b5d69d38daa4af606d1ad7 | pass |
| GRANT-MIRI | `crates/allocx-deque/tests/grant_policy.rs` | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test -p allocx-deque --all-features --test grant_policy` | c632bed4be2274efd2b5d69d38daa4af606d1ad7 | pass |
| APPEND | `crates/allocx-deque/tests/grant_policy.rs`；`crates/allocx-deque/src/vec_deque.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked --all-features -p allocx-deque --lib --test grant_policy` | a9319b993faabfdb745874b642167a0227fbb387 | pass |

本页安全列如列出 `SAFE-DEQUE`，指[组件论证与缺口](../safety/sequence.md#SAFE-DEQUE)，不是单项安全签收。
