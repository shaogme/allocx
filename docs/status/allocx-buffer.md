# allocx-buffer：调用者借出的字节切片

生产包，`no_std`，可直接路径依赖。直接依赖 `allocx-core` 和 `allocx-source`；
`default=[]`，无其他叶包特性，未禁发布，未验证独立发布归档。
下表省略 `allocx_buffer::`；门面 `buffer` 同时开启 `source`，按 `allocx::buffer` 访问。
见 [对齐后缀](../spec/source.md#SOURCE-BUFFER)。安全列 `n/a` 不代表可以跳过原租约和借用检查。

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| B01 | `BufferSource::new` | 默认 | 独占借用 `&mut [MaybeUninit<u8>]`，接受空切片，不分配，不取得字节的初始化证明 | present | exported | unspecified | B-SRC,B-TEST | SOURCE-BUFFER,C7 | SAFE-BUFFER |
| B02 | `BufferSource::{capacity,is_leased}` | 默认 | 原始长度与是否已借出；不提供后缀访问，也不保证下一次成功 | present | exported | unspecified | B-SRC,B-TEST | SOURCE-BUFFER | SAFE-BUFFER |
| B03 | `BufferSource: BoundedExtentSource::max_extent_len` | 默认 | 计算整段对齐后缀的精确长度，不占用来源。忙、无对齐位置或不够长返回 Exhausted | present | exported | unspecified | B-BOUND,B-OFFER | SOURCE-BUFFER,SOURCE-OFFER | SAFE-BUFFER |
| B04 | `BufferSource: ExtentSource::try_acquire` | 默认 | 独占调用，成功交出整段后缀并记一份租约。失败不改变原租约，也不阻止之后的合法请求 | present | exported | unspecified | B-SRC,B-TEST | SOURCE-BUFFER,SOURCE-LEASE | SAFE-BUFFER |
| B05 | `BufferSource: ExtentSource::release_extent` | 默认 | unsafe；必须交回本来源的完整活租约。实现匹配基址、长度和对齐后清空登记；无返回错误，不得用不匹配输入试探 | present | exported | unspecified | B-BOUND,B-TEST | SOURCE-RETURN | SAFE-BUFFER |
| B06 | `BufferSource: Send` | 默认 | 移动连同独占借用和原指针一起移动，不是复制后备区 | present | exported | unspecified | B-BOUND | SOURCE-LEASE,C11 | SAFE-BUFFER |
| B07 | `BufferSource: Sync` | 默认 | 共享观察只看元数据，取得和归还仍需独占，不能凭共享引用写入字节 | present | exported | unspecified | B-BOUND | SOURCE-BUFFER,C10 | SAFE-BUFFER |
| B08 | `BufferSource: Allocate` | 直接依赖 | 仅为引擎提供一份租约，不提供客户块或多个并行租约 | absent | not-exported | n/a | B-SRC,B-BOUND | SOURCE-BUFFER | n/a |
| B09 | `BufferSource: ReclaimFree / PurgeStep` | 直接依赖 | 无后端物理处置权，不从可再次借用推导驻留变化 | absent | not-exported | n/a | B-BOUND | SOURCE-MAINTENANCE | n/a |

## 证据

原生三例覆盖空或不足、对齐借出和精确归还、拒绝后再申请。Arena 的用例额外覆盖
64 KiB 请求取得 96 KiB 后缀。B-CHECK 裸机只验证编译，未在该平台上运行。

| evidence_id | source | kind | target | command | revision | result |
| --- | --- | --- | --- | --- | --- | --- |
| B-SRC | crates/allocx-buffer/src/lib.rs:11-95 | source-only | 通用 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| B-BOUND | crates/allocx-buffer/src/lib.rs:97-125 | source-only | 通用 | n/a | 344263e4065a6a0e951ebc31ab685a94476e7c8a | unknown |
| B-TEST | crates/allocx-buffer/tests/source.rs:19,40,72 | native | x86_64-unknown-linux-gnu | cargo test --locked --offline -p allocx-buffer | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| B-OFFER | crates/allocx-arena/tests/retained.rs:110 | native | x86_64-unknown-linux-gnu | cargo test --locked --offline -p allocx-arena --test retained --test source_reentry | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |
| B-CHECK | crates/allocx-buffer/Cargo.toml:1 | compile | thumbv6m-none-eabi | cargo check --locked --offline -p allocx-buffer --all-features --target thumbv6m-none-eabi | 0b31a087d4b240a4f7077d7f7bf335e271e2be6f | pass |

本页安全列如列出 `SAFE-BUFFER`，指[组件论证与缺口](../safety/engines.md#SAFE-BUFFER)，不是单项安全签收。
