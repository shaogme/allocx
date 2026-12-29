# `allocx-arc`：原子共享所有权

生产库，`no_std`，可直接依赖，默认特性为空。默认普通依赖：allocx-core（仅 ptr 原子目标）。
[清单](../../crates/allocx-arc/Cargo.toml) 未禁止发布；不表示已发布或独立归档验证通过。
下表相对 [`allocx_arc`](../../crates/allocx-arc/src/lib.rs)；门面 `arc` 对应 `allocx::arc`，另需指针宽原子。

`基础` 表示无额外叶包特性，不代表所有目标均已验证。`A/B: Release` 表示分配器句柄；约束按各行补充。
`Arc<T,A>` 与本包 `Weak<T,A>` 配对，T、A 均为 Sized。ptr 原子指 `target_has_atomic = "ptr"`。跨线程界与本地构造是不同条件。

适用条款：[collection-common](../spec/collection-common.md)、[ownership](../spec/ownership.md)。`safety = n/a` 表示本表未据此签收安全证明，不能用测试通过替代。

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| arc.serde | `Arc::as_serde_value / ArcValueSeed` | feature = "serde"、目标有指针原子 | 只编码显式值视图；在支持指针原子的目标上每次读取产生新的强所有者，不恢复别名或 Weak。 | present | exported | unspecified | SERDE | COLL-ADAPTER | n/a |
| arc.new | `Arc::try_new_in, TryNewIn` | ptr 原子 · 基础 | 失败以 SharedAllocError 完整返还 T、A；成功取得强票。 | present | exported | unspecified | NEW,RUN | OWNER-SHARED | SAFE-ARC |
| arc.default | `TryDefaultIn / TryDefault for Arc` | ptr 原子，T: Default；默认句柄另需 A: Default | 只构造一次默认载荷，普通构造失败保留该值与原句柄、原错误；无 Clone bound。 | present | exported | unspecified | CAPDEFAULT,CAPMIRI | CORE-RECOVERY,OWNER-SHARED | SAFE-ARC |
| arc.parts | `SharedAllocError, SharedAllocParts` | ptr 原子 · 基础 | 再导出 Core BuildError/BuildParts，into_parts 取出 error、value、allocator。 | present | exported | unspecified | ERR | OWNER-SHARED | SAFE-ARC |
| arc.cyclic | `Arc::try_new_cyclic_in, CyclicError` | ptr 原子 · 基础 | Allocate 带未调用回调和 A，Init 仅带回调错误。回调中 Weak 未发布，失败后逃逸票仍可持块。 | present | exported | unspecified | NEW,ERR,RUN | OWNER-CYCLIC | SAFE-ARC |
| arc.borrow | `Arc::get, Deref` | ptr 原子 · 基础 | 强票维持共享的 &T，不产生新票。 | present | exported | unspecified | VIEW | OWNER-SHARED | SAFE-ARC |
| arc.clone | `Arc::try_clone, TryClone` | ptr 原子 · 基础 | 无需复制 T 或 A，满则 RefCountError::StrongCountOverflow。 | present | exported | unspecified | RC | OWNER-SHARED | SAFE-ARC |
| arc.weak | `Arc::try_downgrade, TryDowngrade` | ptr 原子 · 基础 | 新弱票或 WeakCountOverflow。 | present | exported | unspecified | RC | OWNER-SHARED | SAFE-ARC |
| arc.copy-weak | `Weak::try_clone, TryClone` | ptr 原子 · 基础 | 强票归零后仍可增加弱票，溢出不取票。 | present | exported | unspecified | RC | OWNER-SHARED | SAFE-ARC |
| arc.upgrade | `Weak::try_upgrade, TryUpgrade` | ptr 原子 · 基础 | 无活强票 Ok(None)，成功 Ok(Some(强票))，溢出为 Err。 | present | exported | unspecified | RC,RUN | OWNER-SHARED | SAFE-ARC |
| arc.counts | `Arc::strong_count, Arc::weak_count, Weak::strong_count` | ptr 原子 · 基础 | 计数仅供观察；强为零也可能尚在循环初始化。 | present | exported | unspecified | COUNT | OWNER-SHARED | SAFE-ARC |
| arc.weak-count | `Weak::weak_count` | ptr 原子 · 基础 | 载荷析构中可能计入隐式守卫；显式弱票数的无条件精确性未签收。 | partial | exported | unspecified | COUNT | OWNER-SHARED | SAFE-ARC |
| arc.unwrap | `Arc::try_unwrap` | ptr 原子 · 基础 | 唯一强票才移出 T，可有弱票；失败 Err(Self)。 | present | exported | unspecified | TAKE,RUN | OWNER-SHARED | SAFE-ARC |
| arc.make-in | `Arc::try_make_mut_in, MakeMutError` | ptr 原子 · T: TryClone | 同型 A 被消费；未使用亦清理。预留或复制失败分别为 Reserve、Payload，不更换原强句柄。 | present | exported | unspecified | WRITE,ERR,RUN | OWNER-SEPARATE | SAFE-ARC |
| arc.make | `Arc::try_make_mut` | ptr 原子 · T: TryClone, A: Clone + Sync | 分离时才复制 A；先尝试取得末强票并移动，否则克隆载荷。旧弱票不改指向。 | present | exported | unspecified | WRITE,RUN | OWNER-SEPARATE | SAFE-ARC |
| arc.last-strong | `Drop for Arc` | ptr 原子 · 基础 | 末强票负责未移出载荷，守卫跨越析构展开，不等于块已释放。 | present | exported | unspecified | TAKE,RUN | OWNER-SHARED,COLL-UNWIND | SAFE-ARC |
| arc.last-weak | `Drop for Weak` | ptr 原子 · 基础 | 末弱票负责释放控制块，再销毁 A。 | present | exported | unspecified | TAKE | OWNER-SHARED | SAFE-ARC |
| arc.panic-copy | `Clone for Arc / Weak` | ptr 原子 · panic-api | 分别增加强票或弱票，溢出 panic。 | present | exported | unspecified | PAN | OWNER-SHARED | SAFE-ARC |
| arc.panic-convert | `Arc::downgrade, Weak::upgrade` | ptr 原子 · panic-api | 溢出 panic；无可用强票仍返回 None。 | present | exported | unspecified | PAN | OWNER-SHARED | SAFE-ARC |
| arc.off | `Clone, downgrade, upgrade` | ptr 原子 · 未启用 panic-api | 本体仅提供相应可恢复操作。 | present | not-exported | unspecified | PAN | OWNER-SHARED | SAFE-ARC |
| arc.panic-new | `Arc::new_in` | panic-api, ptr 原子 | 用显式 A 申请一个控制块；成功取得原始强票，拒绝清理 T 与 A 后 panic。不改变线程界或指针宽原子要求。 | present | exported | unspecified | PAPI-ON,PAPI-RUN | COLL-ADAPTER,OWNER-SHARED | SAFE-ARC |
| arc.panic-additions-off | `Arc::new_in` | 未启用 panic-api, ptr 原子 | try_new_in 仍返含 T、A 的 SharedAllocError；循环初始化仍保留回调错误。 | present | not-exported | unspecified | PAPI-OFF | COLL-ADAPTER | SAFE-ARC |
| arc.missing | `Weak::new, Weak: Deref, Arc::get_mut, DerefMut, 裸块转换` | ptr 原子 · 所有特性组合 | 没有绕过升级、分离或控制块持有关系的入口。 | absent | not-exported | n/a | T,VIEW,WRITE | n/a | n/a |
| arc.thread | `Arc, Weak: Send + Sync` | ptr 原子 · 基础 | T: Send + Sync、A: Send；句柄可由末次释放者销毁，不能因此任意共享借出 A。 | present | exported | unspecified | T,MODEL,RUN | OWNER-SHARED | SAFE-ARC |
| arc.off-target | `Arc, Weak 及关联接口` | 无 ptr 原子 | 整包 cfg 不导出这些名字；thumbv6m-none-eabi 上空库能通过编译。 | present | not-exported | unspecified | T,THUMB | OWNER-SHARED | SAFE-ARC |

## 证据

源码行号按 `344263e`。本机用 rustc 1.100.1 在 `0b31a08` 分包执行全特性测试，合计 26 项通过（含文档测试）。
`RUN` 只记录该测试集的运行结果，不代表每个泛型、功能组合、析构路径都实测。其中 11 项库内测试使用 Loom 替身，另列 `MODEL`；原生集成用例链接正式原子实现。

在 `da24e65` 的单线程观察中，含一个自弱引用的值于析构内读到强票 0、升级失败、弱计数 2。此时守卫尚未退出；不代表多了一个显式句柄或已证泄漏。本包的弱计数还可能来自不同时刻的原子读取。这是 [COLLECTION-PANIC](../governance/open-issues.md) 的待决现象，不是对读数 2 的契约承诺。

| evidence_id | source | kind | target | command | revision | result |
| --- | --- | --- | --- | --- | --- | --- |
| CAPDEFAULT | `crates/allocx/tests/default_owners.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx --features box,rc,arc,vec,indextree,indexmap --test default_owners` | 79ece54e220eabb845ed956b34fb6e850c2dc995 | pass |
| CAPMIRI | `crates/allocx/tests/default_owners.rs` | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked -p allocx --features box,rc,arc,vec,indextree,indexmap --test default_owners` | 79ece54e220eabb845ed956b34fb6e850c2dc995 | pass |
| PAPI-ON | `tests/traits-contract/examples/panic_surface.rs`；`scripts/check-panic-surface.py` | compile | x86_64-unknown-linux-gnu | `python3 scripts/check-panic-surface.py`（仅 arc + panic-api 的独立调用） | 0c1144969db0fb8a5b3da7dbac82a5cf4e50ac64 | pass |
| PAPI-OFF | `tests/traits-contract/examples/panic_surface.rs`；`scripts/check-panic-surface.py` | compile-fail | x86_64-unknown-linux-gnu | `python3 scripts/check-panic-surface.py`（仅 arc，逐调用核对 E0599） | 0c1144969db0fb8a5b3da7dbac82a5cf4e50ac64 | pass |
| PAPI-RUN | `crates/allocx-arc/tests/panic_api.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked --offline --all-features -p allocx-arc --test panic_api` | 0c1144969db0fb8a5b3da7dbac82a5cf4e50ac64 | pass |
| T | `crates/allocx-arc/src/lib.rs:4,81,87,852,861` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| NEW | `crates/allocx-arc/src/lib.rs:165,205,221` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| ERR | `crates/allocx-arc/src/lib.rs:22,46,64`；`crates/allocx-core/src/recovery.rs:98,109` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| SERDE | `crates/allocx/tests/serde_owners.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx --features rc,arc,cow,serde --test serde_owners` | 08681ecaeb7c | pass |
| VIEW | `crates/allocx-arc/src/lib.rs:332,755` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| RC | `crates/allocx-arc/src/lib.rs:171,187,355,378,445,465` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| COUNT | `crates/allocx-arc/src/lib.rs:341,347,426,433,717` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| TAKE | `crates/allocx-arc/src/lib.rs:393,717,741,825` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| WRITE | `crates/allocx-arc/src/lib.rs:246,264,277,311` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| PAN | `crates/allocx-arc/src/lib.rs:869,882,890,903` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| RUN | `crates/allocx-arc/tests/arc.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked --offline -j 4 -p allocx-arc --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| MODEL | `crates/allocx-arc/src/lib.rs:32,489,543` | model | x86_64-unknown-linux-gnu | `cargo test --locked --offline -j 4 -p allocx-arc --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| THUMB | `crates/allocx-arc/src/lib.rs:1` | compile | thumbv6m-none-eabi | `cargo check --locked --offline --target thumbv6m-none-eabi -p allocx-arc` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |

本页安全列如列出 `SAFE-ARC`，指[组件论证与缺口](../safety/owners.md#SAFE-ARC)，不是单项安全签收。
