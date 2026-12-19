# `allocx-cow`：借用与拥有态转换

生产库，`no_std`，可直接依赖，默认特性为空。默认普通依赖：allocx-core、allocx-string、allocx-vec。
[清单](../../crates/allocx-cow/Cargo.toml) 未禁止发布；不表示已发布或独立归档验证通过。
下表相对 [`allocx_cow`](../../crates/allocx-cow/src/lib.rs)；门面 `cow` 对应 `allocx::cow`。

`基础` 表示无额外叶包特性，不代表所有目标均已验证。下表的约束按各行补充。
`Cow<'a,B,A>` 的 `B` 是视图，不是分配器；`A: Release + ?Sized`，`B: ToOwnedIn<&'a A> + ?Sized`。下表 `O` 是该映射的 `Owned`。

适用条款：[ownership](../spec/ownership.md)。`safety = n/a` 表示本表未据此签收安全证明，不能用测试通过替代。

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| cow.serde | `Cow::serialize / CowStrOwnedSeed / CowSliceOwnedSeed` | feature = "serde" | 本体只写视图；字符串与切片在目标域生成 Owned，不从 wire 借出临时存储。 | present | exported | unspecified | SERDE | COLL-ADAPTER | n/a |
| cow.protocol | `ToOwnedIn<H>::Owned, try_to_owned_in` | H: Release | O 须实现 TryFromBorrowedIn；默认委托目标构造，可由实现者改写。 | present | exported | unspecified | MAP | OWNER-COW | SAFE-COW |
| cow.text | `ToOwnedIn<&A> for str` | 基础 | 目标 `String<&A>`，申请失败带回借用句柄。 | present | exported | unspecified | MAP | OWNER-COW | SAFE-COW |
| cow.slice | `ToOwnedIn<&A> for [T]` | T: Clone | 目标 `Vec<T,&A>`，元素 Clone 展开不是资源错误。 | present | exported | unspecified | MAP | OWNER-COW | SAFE-COW |
| cow.borrowed | `Cow::Borrowed, borrowed` | 基础 | 同时借用视图与 A，无申请，无载荷复制。 | present | exported | unspecified | STATE | OWNER-COW | SAFE-COW |
| cow.owned | `Cow::Owned, owned` | 基础 | 接管 O；可匹配移出，不要求自定义 O 一定含分配器字段。 | present | exported | unspecified | STATE | OWNER-COW | SAFE-COW |
| cow.read | `Cow::is_borrowed, is_owned, Deref, AsRef` | 基础 | 观察判别态；读取得到 &B，拥有态经 Borrow。 | present | exported | unspecified | STATE,VIEW | OWNER-COW | SAFE-COW |
| cow.convert | `Cow::try_to_mut` | 借用态 | 先建 O，再替换；返回 &mut O，错误保原态。 | present | exported | unspecified | EDIT,RUN | OWNER-COW | SAFE-COW |
| cow.reuse | `Cow::try_to_mut` | 拥有态 | 直接借出 &mut O，不再调用转换。 | present | exported | unspecified | EDIT,RUN,GRANT,GRANT-MIRI | OWNER-COW | SAFE-COW |
| cow.panic-to-mut | `Cow::to_mut` | panic-api | 返回 &mut Owned，不是 &mut B。物化失败保留借用态并转 panic；已拥有时直接借用，不重新复制。 | present | exported | unspecified | PAPI-ON,PAPI-RUN | COLL-ADAPTER,OWNER-COW | SAFE-COW |
| cow.panic-additions-off | `Cow::to_mut` | 未启用 panic-api | try_to_mut 仍返回转换错误和目标拥有态借用；无隐式 ToOwned 或 DerefMut。 | present | not-exported | unspecified | PAPI-OFF | COLL-ADAPTER | SAFE-COW |
| cow.error | `CowBuildError` | 基础 | Core BuildInError 别名；error 返回原因、allocator 返回句柄借用，into_parts 交还原因与句柄。 | present | exported | unspecified | ERR | OWNER-COW | SAFE-COW |
| cow.drop | `Cow 字段清理` | 基础 | 只在拥有态销毁尚未取走的 O；借用态不销毁来源。 | present | exported | unspecified | STATE | OWNER-COW | SAFE-COW |
| cow.send | `Send for Cow` | 基础 | B、A 均 Sync，O: Send；类型还须能传递借用变体。 | present | exported | unspecified | STATE | OWNER-COW | SAFE-COW |
| cow.sync | `Sync for Cow` | 基础 | B、A、O 均 Sync。 | present | exported | unspecified | STATE | OWNER-COW | SAFE-COW |
| cow.missing | `Clone, TryClone, DerefMut, into_owned, try_into_owned` | 所有特性组合 | 转换可能失败；要取出已拥有值可匹配 Owned。 | absent | not-exported | n/a | VIEW,EDIT | n/a | n/a |

## 证据

借用态始终没有自有票。物化字符串委托 String 的精确默认；物化切片委托 Vec 的已知长度和可接受余量默认。已有拥有态只借出原所有者。
性能对照未在本页签收。新增证据对应所列实现提交；原有行仍为历史快照。

源码行号按 `344263e`。本机用 rustc 1.100.1 在 `0b31a08` 分包执行全特性测试，合计 5 项通过（含文档测试）。
`RUN` 只记录该测试集的运行结果，不代表每个泛型、功能组合、析构路径都实测。

门面只启用 `cow` 不会自动导出 `allocx::vec` 或 `allocx::string`。借用转拥有即使成功也不必产生新块，例如空串或零尺寸元素的切片。

| evidence_id | source | kind | target | command | revision | result |
| --- | --- | --- | --- | --- | --- | --- |
| PAPI-ON | `tests/traits-contract/examples/panic_surface.rs`；`scripts/check-panic-surface.py` | compile | x86_64-unknown-linux-gnu | `python3 scripts/check-panic-surface.py`（仅 cow + panic-api 的独立调用） | 0c1144969db0fb8a5b3da7dbac82a5cf4e50ac64 | pass |
| PAPI-OFF | `tests/traits-contract/examples/panic_surface.rs`；`scripts/check-panic-surface.py` | compile-fail | x86_64-unknown-linux-gnu | `python3 scripts/check-panic-surface.py`（仅 cow，逐调用核对 E0599） | 0c1144969db0fb8a5b3da7dbac82a5cf4e50ac64 | pass |
| PAPI-RUN | `crates/allocx-cow/tests/panic_api.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked --offline --all-features -p allocx-cow --test panic_api` | 0c1144969db0fb8a5b3da7dbac82a5cf4e50ac64 | pass |
| MAP | `crates/allocx-cow/src/lib.rs:13,23,27`；`crates/allocx-core/src/capabilities.rs:85` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| STATE | `crates/allocx-cow/src/lib.rs:31,52,56,61` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| VIEW | `crates/allocx-cow/src/lib.rs:87,99` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| SERDE | `crates/allocx/tests/serde_owners.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx --features rc,arc,cow,serde --test serde_owners` | 08681ecaeb7c | pass |
| EDIT | `crates/allocx-cow/src/lib.rs:71,78` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| ERR | `crates/allocx-cow/src/lib.rs:7`；`crates/allocx-core/src/recovery.rs:138,160` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| RUN | `crates/allocx-cow/tests/cow.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked --offline -j 4 -p allocx-cow --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| GRANT | `crates/allocx-cow/tests/grant_policy.rs` | native | x86_64-unknown-linux-gnu | `cargo test -p allocx-cow --all-features --test grant_policy` | c632bed4be2274efd2b5d69d38daa4af606d1ad7 | pass |
| GRANT-MIRI | `crates/allocx-cow/tests/grant_policy.rs` | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test -p allocx-cow --all-features --test grant_policy` | c632bed4be2274efd2b5d69d38daa4af606d1ad7 | pass |

本页安全列如列出 `SAFE-COW`，指[组件论证与缺口](../safety/owners.md#SAFE-COW)，不是单项安全签收。
