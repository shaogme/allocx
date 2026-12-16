# allocx-index：槽号只在登记期间有效

[包清单](../../crates/allocx-index/Cargo.toml) · [公开入口](../../crates/allocx-index/src/lib.rs) · [Core 指针来源](../../crates/allocx-core/src/invariants.md#C11)

生产库，`no_std`，可直接依赖。无 Cargo 特性、无依赖，禁止 `unsafe`。

## 操作与配置

路径相对 `allocx_index::`。本包没有目标专用入口。定长索引内含存储，分列版本由调用者维持同一控制块与原列的独占配对。

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| I01 | `Radix<N>::empty / count` | 默认 | 容量为零也可构造；计当前键数。 | present | exported | unspecified | ROOT,DIFF | C11 | SAFE-INDEX |
| I02 | `Radix::find / lookup` | 默认 | 比较完整键；后者同时给出实际分支数，未命中也可能访问分支。 | present | exported | unspecified | ROOT,DIFF | C11 | SAFE-INDEX |
| I03 | `Radix::insert / remove` | 默认 | 重复或满表不插入，删除不存在的键也返回 None；不改变其他存量槽号。 | present | exported | unspecified | ROOT,DIFF | C11 | SAFE-INDEX |
| I04 | `Queues<N,K>::empty / front / contains` | 默认 | 每槽最多在一队；读未登记槽或非法队号不返回有效成员。 | present | exported | unspecified | QUEUE | C11 | SAFE-INDEX |
| I05 | `Queues::push / detach` | 默认 | 移到队首或摘除；非法序号忽略。 | present | exported | unspecified | QUEUE | C11 | SAFE-INDEX |
| I06 | `Directory::LIMIT / initialize / count; Fork, Columns` | 默认 | 四列必须等长且不超过 2³¹−1 项；维度错误不改列。 | present | exported | unspecified | COL,DIFF | C11 | SAFE-INDEX |
| I07 | `Directory::lookup / insert / remove` | 默认 | 用原列查完整键；删除可折叠分叉、回收槽位。错配或篡改列是逻辑错误，可能 panic。 | present | exported | unspecified | COL,DIFF | C11 | SAFE-INDEX |
| I08 | `Heads<K>::initialize; Links` | 默认 | next、prev、class 等长，槽数不超过 u32::MAX，K≤255；拒绝不写输入。 | present | exported | unspecified | HEAD,DIFF | C11 | SAFE-INDEX |
| I09 | `Heads::front / contains / detach / push` | 默认 | 与登记时原列配合，摘挂保持其他成员相对顺序；越界插入无效。 | present | exported | unspecified | HEAD,DIFF | C11 | SAFE-INDEX |
| I10 | `跨代 owner token` | 所有配置 | 删除后槽号可立即复用，未提供代次、指针或释放凭据。 | absent | not-exported | n/a | ROOT,COL | C11 | n/a |

## 引擎怎样使用整数键

若键是地址右移 `k` 位，每条 Patricia 路径的分歧位严格递减，单趟最多访问 `usize::BITS − k` 个分支，然后比较完整叶键。插入可走两趟；不能把单趟深度理解为整个操作的读取次数。

例如删掉唯一键再插入另一个键，新旧槽号可以相同。使用索引的 [Arena](../spec/arena.md)、[Buddy](../spec/buddy.md) 与 [Slab](../spec/slab.md) 仍须保存原所有者并核验当前登记。这也是为何公开的整数槽号不能代替任一引擎的客户块。

## 证据

源码定位以 `344263e` 为准。本轮在文档候选基线 `0b31a08` 使用 Rust 1.100.1；本包代码与 `344263e` 相同。清单未禁止发布，不代表已发布或通过独立归档验证。

| evidence_id | source | kind | target | command | revision | result |
| --- | --- | --- | --- | --- | --- | --- |
| ROOT | crates/allocx-index/src/lib.rs:1–165 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| QUEUE | crates/allocx-index/src/lib.rs:168–230 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| COL | crates/allocx-index/src/compact.rs:4–155 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| HEAD | crates/allocx-index/src/chains.rs:3–89 | source-only | 同上表 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| DIFF | crates/allocx-index/src/lib.rs:233，crates/allocx-index/tests/compact.rs:6，crates/allocx-index/tests/chains.rs:4 | native | x86_64-unknown-linux-gnu | `cargo test -j 3 --locked --offline -p allocx-index` | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |

本页安全列如列出 `SAFE-INDEX`，指[组件论证与缺口](../safety/engines.md#SAFE-INDEX)，不是单项安全签收。
