# `allocx-string`：UTF-8 的部分写入与恢复

生产库，`no_std`，可直接依赖，默认特性为空。普通依赖：allocx-core、allocx-vec、serde（可选）。
[清单](../../crates/allocx-string/Cargo.toml) 未禁止发布；不表示已发布或独立归档验证通过。
下表相对 [`allocx_string`](../../crates/allocx-string/src/lib.rs)；门面 `string` 对应 `allocx::string`。

`基础` 表示无额外叶包特性，不代表所有目标均已验证。`A/B: Release` 表示分配器句柄；约束按各行补充。
未标类型的方法属于 `String<A>`；`char` 是 Unicode 标量值，以下长度、容量和编辑位置均为字节。

适用条款：[collection-common](../spec/collection-common.md)、[sequence](../spec/sequence.md)。`safety = n/a` 表示本表未据此签收安全证明，不能用测试通过替代。

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| string.literal | `try_format!, try_format_in, FormatBuildError; format!` | 基础；format! 另需 panic-api | 一次写入指定域；失败包拥有完整的已写片段及原始原因，不重放。 | present | exported | unspecified | ADAPTER | SEQ-FORMAT | SAFE-STRING |
| string.new | `new_in / NewIn, len, usable_capacity, is_empty, allocator / AllocatorAware` | 基础 | 空构造不申请，持有 A。 | present | exported | unspecified | NEW,APPEND | COLL-HANDLE | SAFE-STRING |
| string.capacity | `try_with_capacity_in / TryWithCapacityIn` | 基础 | 构造失败给 ReserveError，不返 A。 | present | exported | unspecified | NEW | SEQ-UTF8 | SAFE-STRING |
| string.policy | `try_with_capacity_with_policy_in, try_reserve_with` | 基础 | 传入的两项策略只作用于新的票；可用容量已足时不重签。 | present | exported | unspecified | GRANT | SEQ-UTF8 | SAFE-STRING |
| string.grant | `allocation_request, requested_bytes, requested_capacity, granted_bytes, spare_capacity` | 基础 | 分开观察原布局、授权及字节容量；不暴露未初始化值。 | present | exported | unspecified | GRANT | SEQ-UTF8 | SAFE-STRING |
| string.view | `as_str, as_mut_str, AsRef, Deref(Mut), Borrow(Mut)` | 基础 | 投影为 str，不提供可变字节数组。 | present | exported | unspecified | VIEW | SEQ-UTF8 | SAFE-STRING |
| string.value | `Display, PartialEq, Eq, Hash` | 基础 | 按文本比较、显示或散列；Display 不向本串追加。 | present | exported | unspecified | VIEW | SEQ-UTF8 | SAFE-STRING |
| string.text | `try_from_str_in` | 基础 | 复制借入文本，按追加策略增长；失败不返 A。 | present | exported | unspecified | COPY | SEQ-UTF8 | SAFE-STRING |
| string.borrowed | `TryFromBorrowedIn<str, &A> for String<&A>` | 基础 | A 可 ?Sized；按文本长度预建，错误带回借用句柄。 | present | exported | unspecified | COPY | COLL-HANDLE | SAFE-STRING |
| string.utf8 | `try_from_utf8, StringFromUtf8Error` | 基础 | 验证后接管 Vec；错误上用 utf8_error、valid_up_to、error_len、into_bytes 定位并取回原向量。 | present | exported | unspecified | UTF,RUN,GRANT,GRANT-MIRI | SEQ-UTF8 | SAFE-STRING |
| string.reserve | `try_reserve / TryReserve` | 基础 | 预留额外字节，失败保原串。 | present | exported | unspecified | UTF | SEQ-UTF8 | SAFE-STRING |
| string.fragment | `try_push_str, try_push_str_with` | 基础 | 单个借入片段全部写入或返回 ReserveError。 | present | exported | unspecified | UTF,APPEND | SEQ-UTF8 | SAFE-STRING |
| string.char | `try_push, try_push_with / TryPush, StringPushError, pop` | 基础 | 加入失败交回整个 char；弹出末标量或 None。 | present | exported | unspecified | EDIT,APPEND | SEQ-UTF8 | SAFE-STRING |
| string.index | `remove, truncate, StringIndexError` | 基础 | 越界与非边界分开报错；只允许 truncate 位于末尾。 | present | exported | unspecified | EDIT | SEQ-UTF8 | SAFE-STRING |
| string.insert | `try_insert_str, try_insert_str_with, StringEditError` | 基础 | 可插至末尾，先判位置再预留，两类错误均保原内容。 | present | exported | unspecified | EDIT,APPEND | SEQ-UTF8 | SAFE-STRING |
| string.clear | `clear` | 基础 | 移除内容，不缩容。 | present | exported | unspecified | EDIT | COLL-HANDLE | SAFE-STRING |
| string.format | `try_write_fmt, try_write_fmt_with, WriteFmtError, WriteFmtCause` | 基础 | 一次格式化，Reserve 优先于 Format。用 cause、original_len、appended_bytes 取原因和进度。 | present | exported | unspecified | FMT,RUN,APPEND | SEQ-FORMAT | SAFE-STRING |
| string.build | `try_from_iter_in / TryFromIterIn, StringFromIterError, StringFromIterParts` | 基础 | 按字符数下界预留字节。初错无失败项，途中错有完整 char，均返部分串和尾流。 | present | exported | unspecified | STREAM,RUN | COLL-STREAM,SEQ-UTF8 | SAFE-STRING |
| string.default | `TryFromIterIn::try_from_iter` | 基础 | A: Default，仍返回可恢复错误。 | present | exported | unspecified | STREAM | COLL-ADAPTER | SAFE-STRING |
| string.extend | `try_extend, try_extend_with / TryExtend<char>` | 基础 | 逐字符借用迭代器，失败返回 PushError，成功内容保留。 | present | exported | unspecified | STREAM,APPEND | COLL-STREAM | SAFE-STRING |
| string.clone-in | `try_clone_in / TryCloneIn` | 基础 | 在 B 复制有效字节，失败只返 ReserveError。 | present | exported | unspecified | COPY | COLL-HANDLE | SAFE-STRING |
| string.clone | `try_clone / TryClone` | 基础 | A: Clone；用复制出的句柄。 | present | exported | unspecified | COPY | COLL-HANDLE | SAFE-STRING |
| string.collect | `FromIterator<char>` | panic-api | A: Default；错误 panic。 | present | exported | unspecified | PAN | COLL-ADAPTER | SAFE-STRING |
| string.standard | `Extend<char>` | panic-api | 无默认句柄要求，panic 前可能已有成功字符。 | present | exported | unspecified | PAN | COLL-ADAPTER | SAFE-STRING |
| string.off | `FromIterator<char>, Extend<char>` | 未启用 panic-api | 保留 fallible 入口。 | present | not-exported | unspecified | PAN | COLL-ADAPTER | SAFE-STRING |
| string.panic-capacity | `String::with_capacity_in / from_str_in / reserve` | panic-api | 用显式 A 和 UTF-8 字节容量，沿用各对应入口的请求策略。申请拒绝转 panic，不重试。 | present | exported | unspecified | PAPI-ON,PAPI-RUN | COLL-ADAPTER,SEQ-UTF8 | SAFE-STRING |
| string.panic-append | `String::push / push_str` | panic-api | 一次加入一个 Unicode 标量或完整借入片段；拒绝转 panic，不留下半个字符或片段。 | present | exported | unspecified | PAPI-ON,PAPI-RUN | COLL-ADAPTER,SEQ-UTF8 | SAFE-STRING |
| string.panic-insert | `String::insert_str` | panic-api | 先验证字节位置，越界或不是字符边界时不申请；索引错误和预留拒绝各自转 panic。 | present | exported | unspecified | PAPI-ON,PAPI-RUN | COLL-ADAPTER,SEQ-UTF8 | SAFE-STRING |
| string.panic-additions-off | `String::with_capacity_in / from_str_in / reserve / push / push_str / insert_str` | 未启用 panic-api | 保留 try 版以及带进度的 try_write_fmt；remove / truncate 仍返回 Result。 | present | not-exported | unspecified | PAPI-OFF | COLL-ADAPTER | SAFE-STRING |
| string.serialize | `Serialize` | serde | 序列化为文本而非字节数组。 | present | exported | unspecified | SER | SEQ-UTF8 | SAFE-STRING |
| string.seed | `StringDeserializeSeed::new, DeserializeSeed` | serde | 消费句柄，复制借入文本；错误映射到反序列化器。 | present | exported | unspecified | SER | COLL-HANDLE | SAFE-STRING |
| string.off-serde | `Serialize, StringDeserializeSeed` | 未启用 serde | 不导出适配器。 | present | not-exported | unspecified | SER | COLL-HANDLE | SAFE-STRING |
| string.writer | `FmtSink: fmt::Write` | 基础 | 包内用临时写入器保存首次申请失败；不是 String 上的实现。 | present | not-exported | unspecified | FMT | SEQ-FORMAT | SAFE-STRING |
| string.absent | `String: fmt::Write / IntoIterator / Deserialize / Clone, String::into_bytes` | 所有特性组合 | 使用 try_write_fmt、显式 chars 或 bytes、Seed 及 try_clone；into_bytes 在 UTF-8 错误上。 | absent | not-exported | n/a | VIEW,FMT,UTF,SER | n/a | n/a |

## 证据

String 按字节观察请求与授权。普通构造、增长和克隆仍为精确签发；显式策略只作用于新的票。UTF-8 成功转换接管原票，失败退还原向量。
本组件用 `usable_capacity()` 表示可用容量，不保留 `capacity()` 别名。它描述当代授权，不是已初始化长度、归还布局或底层占用。策略类型可经 `allocx_core::typed::ReservePolicy` 或门面 `allocx::core::typed::ReservePolicy` 使用。

源码行号按 `344263e`。本机用 rustc 1.100.1 在 `0b31a08` 分包执行全特性测试，合计 15 项通过（含文档测试）。
`RUN` 只记录该测试集的运行结果，不代表每个泛型、功能组合、析构路径都实测。

| evidence_id | source | kind | target | command | revision | result |
| --- | --- | --- | --- | --- | --- | --- |
| PAPI-ON | `tests/traits-contract/examples/panic_surface.rs`；`scripts/check-panic-surface.py` | compile | x86_64-unknown-linux-gnu | `python3 scripts/check-panic-surface.py`（仅 string + panic-api 的独立调用） | 0c1144969db0fb8a5b3da7dbac82a5cf4e50ac64 | pass |
| PAPI-OFF | `tests/traits-contract/examples/panic_surface.rs`；`scripts/check-panic-surface.py` | compile-fail | x86_64-unknown-linux-gnu | `python3 scripts/check-panic-surface.py`（仅 string，逐调用核对 E0599） | 0c1144969db0fb8a5b3da7dbac82a5cf4e50ac64 | pass |
| PAPI-RUN | `crates/allocx-string/tests/panic_api.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked --offline --all-features -p allocx-string --test panic_api` | 0c1144969db0fb8a5b3da7dbac82a5cf4e50ac64 | pass |
| ADAPTER | `crates/allocx-string/tests/format_literal.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx-string --all-features --test format_literal` | ebc8f0f6ad5842285b74cad7c56de95494f59c19 | pass |
| NEW | `crates/allocx-string/src/lib.rs:87,110,219,228` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| VIEW | `crates/allocx-string/src/lib.rs:254,434,440,466,528` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| UTF | `crates/allocx-string/src/lib.rs:59,81,305,313,318` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| EDIT | `crates/allocx-string/src/lib.rs:34,51,337,355,363,394,409,416` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| COPY | `crates/allocx-string/src/lib.rs:118,208,268,279,286` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| FMT | `crates/allocx-string/src/lib.rs:24,332`；`crates/allocx-string/src/write_fmt.rs:16,26,73,90` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| STREAM | `crates/allocx-string/src/lib.rs:92,158,183,294,344`；`crates/allocx-core/src/capabilities.rs:144,157` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| PAN | `crates/allocx-string/src/lib.rs:193,201` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| SER | `crates/allocx-string/src/lib.rs:101,481,489,519` | source-only | 按接口行 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| RUN | `crates/allocx-string/tests/string.rs`；`crates/allocx-string/tests/write_fmt.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked --offline -j 4 -p allocx-string --all-features` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| GRANT | `crates/allocx-string/tests/grant_policy.rs` | native | x86_64-unknown-linux-gnu | `cargo test -p allocx-string --all-features --test grant_policy` | c632bed4be2274efd2b5d69d38daa4af606d1ad7 | pass |
| GRANT-MIRI | `crates/allocx-string/tests/grant_policy.rs` | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test -p allocx-string --all-features --test grant_policy` | c632bed4be2274efd2b5d69d38daa4af606d1ad7 | pass |
| APPEND | `crates/allocx-string/tests/grant_policy.rs`；`crates/allocx-string/tests/write_fmt.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked --all-features -p allocx-string --test grant_policy --test write_fmt` | a9319b993faabfdb745874b642167a0227fbb387 | pass |

本页安全列如列出 `SAFE-STRING`，指[组件论证与缺口](../safety/sequence.md#SAFE-STRING)，不是单项安全签收。
