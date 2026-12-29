# `allocx-box`：单值独占

生产库，`no_std`，可直接依赖，默认特性为空。默认普通依赖：allocx-core。
[清单](../../crates/allocx-box/Cargo.toml) 未禁止发布；不表示已发布或独立归档验证通过。
下表相对 [`allocx_box`](../../crates/allocx-box/src/lib.rs)；门面 `box` 对应 `allocx::boxed`。

`基础` 表示无额外叶包特性，不代表所有目标均已验证。`A/B: Release` 表示分配器句柄；约束按各行补充。
`Box<T,A>` 的 `T` 与按值持有的 `A` 都为 Sized；可用 `&dyn Release` 作句柄，不等于能直接容纳 DST。

适用条款：[collection-common](../spec/collection-common.md)、[ownership](../spec/ownership.md)。`safety = n/a` 表示本表未据此签收安全证明，不能用测试通过替代。

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| box.serde | `Box::serialize / BoxDeserializeSeed` | feature = "serde" | 本体编码 Sized 载荷，seed 选择目标域；不传地址和授权票。 | present | exported | unspecified | SERDE | COLL-ADAPTER | n/a |
| box.new | `Box::try_new_in, TryNewIn` | 基础 | 成功取得一个值；失败 BoxAllocError 同时保留 T 与 A。 | present | exported | unspecified | NEW,RUN | OWNER-BOX | SAFE-BOX |
| box.default | `TryDefaultIn / TryDefault for Box` | T: Default；默认句柄另需 A: Default | 只构造一次默认载荷，普通构造失败保留该值与原句柄、原错误；无 Clone bound。 | present | exported | unspecified | CAPDEFAULT,CAPMIRI | CORE-RECOVERY,OWNER-BOX | SAFE-BOX |
| box.panic-new | `Box::new_in` | panic-api | 以显式 A 独占一个 Sized 值；拒绝清理 T 与 A 后 panic，不要求它们实现 Debug、Clone 或 Default。 | present | exported | unspecified | PAPI-ON,PAPI-RUN | COLL-ADAPTER,OWNER-BOX | SAFE-BOX |
| box.panic-additions-off | `Box::new_in` | 未启用 panic-api | try_new_in 仍返含值与分配器的 BoxAllocError；不增加 DST 或深拷贝 Clone。 | present | not-exported | unspecified | PAPI-OFF | COLL-ADAPTER | SAFE-BOX |
| box.recover | `BoxAllocError, BoxAllocParts` | 基础 | Core BuildError/BuildParts 的再导出。error 只读原因，into_parts 移出 error、value、allocator。 | present | exported | unspecified | ERR | OWNER-BOX | SAFE-BOX |
| box.access | `Box::allocator, AllocatorAware, get, Deref` | 基础 | 只提供句柄与值的共享借用。 | present | exported | unspecified | VIEW | OWNER-BOX | SAFE-BOX |
| box.edit | `Box::get_mut, DerefMut` | 基础 | 借用整个 Box 才能独占载荷。 | present | exported | unspecified | VIEW | OWNER-BOX | SAFE-BOX |
| box.take | `Box::into_inner` | 基础 | 移出 T，清状态后销毁空壳与句柄；仅正常返回时交付 T。 | present | exported | unspecified | TAKE,RUN | OWNER-BOX | SAFE-BOX |
| box.clone-in | `Box::try_clone_in, TryCloneIn` | 基础 | T: Clone；先备目标槽再复制，申请错误只返 ReserveError，不返 B。 | present | exported | unspecified | COPY | OWNER-BOX | SAFE-BOX |
| box.clone | `Box::try_clone, TryClone` | 基础 | 另需 A: Clone；在复制出的句柄上建立独立载荷。 | present | exported | unspecified | COPY | COLL-HANDLE | SAFE-BOX |
| box.drop | `Box` 字段析构 | 基础 | 无显式 Drop impl。OwnedValue 销毁唯一值，ValueStorage 字段在正常或展开时归还块；零尺寸仍析构值。 | present | exported | unspecified | TAKE,PT | OWNER-BOX,COLL-UNWIND | SAFE-BOX |
| box.send | `Send for Box` | 基础 | T、A 均须 Send，独占所有权连同句柄一起走。 | present | exported | unspecified | THREAD | OWNER-BOX | SAFE-BOX |
| box.sync | `Sync for Box` | 基础 | T、A 均须 Sync；共享访问不提供无保护写。 | present | exported | unspecified | THREAD | OWNER-BOX | SAFE-BOX |
| box.missing | `Box<dyn Trait, A>, Box<[T], A>, into_raw, from_raw, Clone` | 所有特性组合 | 无非定长载荷、裸部件往返及本体 Clone；门面包装器不改变此项。 | absent | not-exported | n/a | NEW,COPY | n/a | n/a |

## 证据

源码行号按 `8e6781e`。[AX-1004](../decisions/AX-1004-typed-prefix.md) 候选版本本机严格来源 Miri 0.1.0（995a63205e）通过 7 项，含泄漏检测。本机用 rustc 1.100.1 在 `0b31a08` 分包执行全特性测试，合计 5 项通过（含文档测试）。
`RUN` 只记录该测试集的运行结果，不代表每个泛型、功能组合、析构路径都实测。

`into_inner` 清理句柄时若展开，已移出的局部值也可能随栈清理；这不表示从原槽再次析构同一值。

| evidence_id | source | kind | target | command | revision | result |
| --- | --- | --- | --- | --- | --- | --- |
| CAPDEFAULT | `crates/allocx/tests/default_owners.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx --features box,rc,arc,vec,indextree,indexmap --test default_owners` | 79ece54e220eabb845ed956b34fb6e850c2dc995 | pass |
| CAPMIRI | `crates/allocx/tests/default_owners.rs` | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked -p allocx --features box,rc,arc,vec,indextree,indexmap --test default_owners` | 79ece54e220eabb845ed956b34fb6e850c2dc995 | pass |
| PAPI-ON | `tests/traits-contract/examples/panic_surface.rs`；`scripts/check-panic-surface.py` | compile | x86_64-unknown-linux-gnu | `python3 scripts/check-panic-surface.py`（仅 box + panic-api 的独立调用） | 0c1144969db0fb8a5b3da7dbac82a5cf4e50ac64 | pass |
| PAPI-OFF | `tests/traits-contract/examples/panic_surface.rs`；`scripts/check-panic-surface.py` | compile-fail | x86_64-unknown-linux-gnu | `python3 scripts/check-panic-surface.py`（仅 box，逐调用核对 E0599） | 0c1144969db0fb8a5b3da7dbac82a5cf4e50ac64 | pass |
| PAPI-RUN | `crates/allocx-box/tests/panic_api.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked --offline --all-features -p allocx-box --test panic_api` | 0c1144969db0fb8a5b3da7dbac82a5cf4e50ac64 | pass |
| NEW | crates/allocx-box/src/lib.rs:15,43,51 | source-only | 按接口行 | n/a | 8e6781ef98aa9e1caf4b131a17338e723dc3c975 | unknown |
| ERR | crates/allocx-box/src/lib.rs:6; crates/allocx-core/src/recovery.rs:98,109,131 | source-only | 按接口行 | n/a | 8e6781ef98aa9e1caf4b131a17338e723dc3c975 | unknown |
| VIEW | crates/allocx-box/src/lib.rs:19,61,66,111,119 | source-only | 按接口行 | n/a | 8e6781ef98aa9e1caf4b131a17338e723dc3c975 | unknown |
| SERDE | `crates/allocx-box/tests/serde_values.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx-box --features serde --test serde_values` | 08681ecaeb7c | pass |
| TAKE | crates/allocx-box/src/lib.rs:71; crates/allocx-core/src/prefix.rs:193,346 | source-only | 按接口行 | n/a | 8e6781ef98aa9e1caf4b131a17338e723dc3c975 | unknown |
| COPY | crates/allocx-box/src/lib.rs:27,35,80,102 | source-only | 按接口行 | n/a | 8e6781ef98aa9e1caf4b131a17338e723dc3c975 | unknown |
| THREAD | crates/allocx-box/src/lib.rs:15; crates/allocx-core/src/ownership.rs:89,93 | source-only | 按接口行 | n/a | 8e6781ef98aa9e1caf4b131a17338e723dc3c975 | unknown |
| PT | crates/allocx-box/tests/box.rs | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked -p allocx-box --test box` | 8e6781ef98aa9e1caf4b131a17338e723dc3c975 | pass |
| RUN | `crates/allocx-box/tests/box.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked --offline -j 4 -p allocx-box --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |

本页安全列如列出 `SAFE-BOX`，指[组件论证与缺口](../safety/owners.md#SAFE-BOX)，不是单项安全签收。
