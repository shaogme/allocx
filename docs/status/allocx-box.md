# `allocx-box`：单值独占

生产库，`no_std`，可直接依赖，默认特性为空。普通依赖：allocx-core。
[清单](../../crates/allocx-box/Cargo.toml) 未禁止发布；不表示已发布或独立归档验证通过。
下表相对 [`allocx_box`](../../crates/allocx-box/src/lib.rs)；门面 `box` 对应 `allocx::boxed`。

`基础` 表示无额外叶包特性，不代表所有目标均已验证。`A/B: Release` 表示分配器句柄；约束按各行补充。
`Box<T,A>` 的 `T` 与按值持有的 `A` 都为 Sized；可用 `&dyn Release` 作句柄，不等于能直接容纳 DST。

适用条款：[collection-common](../spec/collection-common.md)、[ownership](../spec/ownership.md)。`safety = n/a` 表示本表未据此签收安全证明，不能用测试通过替代。

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| box.new | `Box::try_new_in, TryNewIn` | 基础 | 成功取得一个值；失败 BoxAllocError 同时保留 T 与 A。 | present | exported | unspecified | NEW,RUN | OWNER-BOX | SAFE-BOX |
| box.recover | `BoxAllocError, BoxAllocParts` | 基础 | Core BuildError/BuildParts 的再导出。error 只读原因，into_parts 移出 error、value、allocator。 | present | exported | unspecified | ERR | OWNER-BOX | SAFE-BOX |
| box.access | `Box::allocator, AllocatorAware, get, Deref` | 基础 | 只提供句柄与值的共享借用。 | present | exported | unspecified | VIEW | OWNER-BOX | SAFE-BOX |
| box.edit | `Box::get_mut, DerefMut` | 基础 | 借用整个 Box 才能独占载荷。 | present | exported | unspecified | VIEW | OWNER-BOX | SAFE-BOX |
| box.take | `Box::into_inner` | 基础 | 移出 T，清状态后销毁空壳与句柄；仅正常返回时交付 T。 | present | exported | unspecified | TAKE,RUN | OWNER-BOX | SAFE-BOX |
| box.clone-in | `Box::try_clone_in, TryCloneIn` | 基础 | T: Clone；先备目标槽再复制，申请错误只返 ReserveError，不返 B。 | present | exported | unspecified | COPY | OWNER-BOX | SAFE-BOX |
| box.clone | `Box::try_clone, TryClone` | 基础 | 另需 A: Clone；在复制出的句柄上建立独立载荷。 | present | exported | unspecified | COPY | COLL-HANDLE | SAFE-BOX |
| box.drop | `Drop for Box` | 基础 | 先清初始化标志再析构 T；RawBuffer 管块，零尺寸仍析构值。 | present | exported | unspecified | TAKE | OWNER-BOX,COLL-UNWIND | SAFE-BOX |
| box.send | `Send for Box` | 基础 | T、A 均须 Send，独占所有权连同句柄一起走。 | present | exported | unspecified | THREAD | OWNER-BOX | SAFE-BOX |
| box.sync | `Sync for Box` | 基础 | T、A 均须 Sync；共享访问不提供无保护写。 | present | exported | unspecified | THREAD | OWNER-BOX | SAFE-BOX |
| box.missing | `Box<dyn Trait, A>, Box<[T], A>, into_raw, from_raw, Clone` | 所有特性组合 | 无非定长载荷、裸部件往返及本体 Clone；门面包装器不改变此项。 | absent | not-exported | n/a | NEW,COPY | n/a | n/a |

## 证据

源码行号按 `344263e`。本机用 rustc 1.100.1 在 `0b31a08` 分包执行全特性测试，合计 5 项通过（含文档测试）。
`RUN` 只记录该测试集的运行结果，不代表每个泛型、功能组合、析构路径都实测。

`into_inner` 清理句柄时若展开，已移出的局部值也可能随栈清理；这不表示从原槽再次析构同一值。

| evidence_id | source | kind | target | command | revision | result |
| --- | --- | --- | --- | --- | --- | --- |
| NEW | `crates/allocx-box/src/lib.rs:18,47,55` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| ERR | `crates/allocx-box/src/lib.rs:15`；`crates/allocx-core/src/recovery.rs:98,109,131` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| VIEW | `crates/allocx-box/src/lib.rs:23,74,79,86,154,162` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| TAKE | `crates/allocx-box/src/lib.rs:93,144` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| COPY | `crates/allocx-box/src/lib.rs:31,39,104,133` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| THREAD | `crates/allocx-box/src/lib.rs:170,174` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| RUN | `crates/allocx-box/tests/box.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked --offline -j 4 -p allocx-box --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |

本页安全列如列出 `SAFE-BOX`，指[组件论证与缺口](../safety/owners.md#SAFE-BOX)，不是单项安全签收。
