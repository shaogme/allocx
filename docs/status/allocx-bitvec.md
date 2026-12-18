# `allocx-bitvec`：稠密位序列

本包只依赖 Core 和 Vec，无生产全局分配器，不要求原子指令、SIMD 或额外特性。
工作区门面需显式启用 `bitvec`，不连带公开 `allocx::vec`。
逻辑语义见[序列规范](../spec/sequence.md)，边界见[安全说明](../safety/bitvec.md#SAFE-BITVEC)。

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
|---|---|---|---|---|---|---|---|---|---|
| bitvec.storage | `BitVec / new_in / try_with_capacity_bits_in / try_from_elem_in / try_reserve_bits_with / try_shrink_request / try_shrink_to_exact_words` | 基础 | 按总位需求预留完整字；可使用授权内整字，部分字不算逻辑容量；精确请求仍用于归还。 | present | exported | experimental | SRC,TEST,MIRI,CROSS | SEQ-STORAGE,CORE-RECOVERY | SAFE-BITVEC |
| bitvec.bits | `get / replace_bit / try_push / try_push_reserved / pop / try_resize_bits / truncate_bits / clear / fill / try_extend_bits_from` | 基础 | 索引错误不等于 false；已知借入批失败不改变前缀，流式输入则返回失败位和剩余迭代器。 | present | exported | experimental | SRC,TEST,MIRI | CORE-RECOVERY | SAFE-BITVEC |
| bitvec.ops | `Iter / Ones / count_ones / any / all / invert / and_assign / or_assign / xor_assign` | 基础 | 不等长不动任一侧；逻辑尾位始终规范化，非原子操作。 | present | exported | experimental | SRC,TEST,MIRI,M32,MBE | SEQ-STORAGE | SAFE-BITVEC |
| bitvec.wire | `try_from_lsb0_bytes_in / write_lsb0_bytes` | 基础 | 精确缓冲长度、低位先、末字节填充为零；自描述记录另需保存位数。 | present | exported | experimental | SRC,TEST,MIRI,M32,MBE | SEQ-STORAGE | SAFE-BITVEC |
| bitvec.absent | `atomic / rank-select / serde / proxy indexing` | 全部 | 本包不提供这些能力；无按地址查询余量的入口。 | absent | not-exported | n/a | SRC | n/a | n/a |

| evidence_id | source | kind | target | command | revision | result |
|---|---|---|---|---|---|---|
| SRC | `crates/allocx-bitvec/src/lib.rs`；`crates/allocx-bitvec/src/traversal.rs` | source-only | 源码 | n/a | 81bff84a169fefe8d7a384ff9c8fdde50eb9bd15 | unknown |
| TEST | `crates/allocx-bitvec/tests/bits.rs`；`crates/allocx-bitvec/tests/grants.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx-bitvec --lib --tests` | 81bff84a169fefe8d7a384ff9c8fdde50eb9bd15 | pass |
| MIRI | `crates/allocx-bitvec/tests/grants.rs` | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked -p allocx-bitvec --lib --tests` | 81bff84a169fefe8d7a384ff9c8fdde50eb9bd15 | pass |
| M32 | `crates/allocx-bitvec/tests/bits.rs` | miri | i686-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked --target i686-unknown-linux-gnu -p allocx-bitvec --test bits` | 81bff84a169fefe8d7a384ff9c8fdde50eb9bd15 | pass |
| MBE | `crates/allocx-bitvec/tests/bits.rs` | miri | s390x-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked --target s390x-unknown-linux-gnu -p allocx-bitvec --test bits` | 81bff84a169fefe8d7a384ff9c8fdde50eb9bd15 | pass |
| CROSS | `crates/allocx/Cargo.toml`；`crates/allocx-bitvec/src/lib.rs` | compile | thumbv6m-none-eabi | `cargo check -p allocx --no-default-features --features bitvec --target thumbv6m-none-eabi` | 81bff84a169fefe8d7a384ff9c8fdde50eb9bd15 | pass |

严格来源解释执行对较小的随机/穷举子集与真实引擎进行检查；无原子 32 位目标为交叉编译而非原生运行。
Miri 在 i686（32 位）与 s390x（64 位大端）解释执行各 5 项语义测试，含独立编码向量与上游位序转换；不是这些架构的原生硬件执行。
上游 `bit-vec=0.10.1` 是固定开发对照，不出现在生产依赖图。详见[基准协议](../benchmarks/README.md)。
