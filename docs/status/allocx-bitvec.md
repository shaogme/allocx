# `allocx-bitvec`：稠密位序列

本包只依赖 Core 和 Vec，无生产全局分配器，不要求原子指令、SIMD 或额外特性。
工作区门面需显式启用 `bitvec`，不连带公开 `allocx::vec`。
逻辑语义见[序列规范](../spec/sequence.md)，边界见[安全说明](../safety/bitvec.md#SAFE-BITVEC)。

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
|---|---|---|---|---|---|---|---|---|---|
| bitvec.serde | `BitVec::serialize / BitVecDeserializeSeed` | feature = "serde" | 本体写版本、位数、LSB0 字节序列；长度须精确，尾部填充必须为零。 | present | exported | unspecified | SERDE | COLL-ADAPTER | n/a |
| bitvec.storage | `BitVec / new_in / try_with_capacity_bits_in / try_from_elem_in / try_reserve_bits_with / try_shrink_request / try_shrink_to_exact_words` | 基础 | 按总位需求预留完整字；可使用授权内整字，部分字不算逻辑容量；精确请求仍用于归还。 | present | exported | experimental | SRC,TEST,MIRI,CROSS | SEQ-STORAGE,CORE-RECOVERY | SAFE-BITVEC |
| bitvec.bits | `get / replace_bit / try_push / try_push_reserved / pop / try_resize_bits / truncate_bits / clear / fill / try_extend_bits_from` | 基础 | 索引错误不等于 false；已知借入批失败不改变前缀，流式输入则返回失败位和剩余迭代器。 | present | exported | experimental | SRC,TEST,MIRI | CORE-RECOVERY | SAFE-BITVEC |
| bitvec.panic-storage | `BitVec::with_capacity_bits_in / reserve_bits / push / resize_bits` | panic-api | 参数以位为单位，resize_bits 保留显式 ReservePolicy。拒绝转 panic；不足一字的余量不成新槽，未用尾位不计逻辑长度。 | present | exported | experimental | PAPI-ON,PAPI-RUN | COLL-ADAPTER,SEQ-STORAGE,CORE-RECOVERY | SAFE-BITVEC |
| bitvec.panic-stream | `Extend<bool> / FromIterator<bool> for BitVec<A>` | panic-api, FromIterator 另需 A: Default | 逐逻辑位追加，不把填充位当元素；在既有域追加不要求默认分配器。失败转 panic，不交回恢复包。 | present | exported | experimental | PAPI-RUN,PAPI-TRAIT-ON | COLL-ADAPTER,COLL-STREAM | SAFE-BITVEC |
| bitvec.panic-additions-off | `BitVec::with_capacity_bits_in / reserve_bits / push / resize_bits；Extend<bool> / FromIterator<bool>` | 未启用 panic-api | try 入口、错误回收和整字授权仍可用。 | present | not-exported | experimental | PAPI-OFF,PAPI-TRAIT-OFF | COLL-ADAPTER | SAFE-BITVEC |
| bitvec.ops | `Iter / Ones / count_ones / any / all / invert / and_assign / or_assign / xor_assign` | 基础 | 不等长不动任一侧；逻辑尾位始终规范化，非原子操作。 | present | exported | experimental | SRC,TEST,MIRI,M32,MBE | SEQ-STORAGE | SAFE-BITVEC |
| bitvec.wire | `try_from_lsb0_bytes_in / write_lsb0_bytes` | 基础 | 精确缓冲长度、低位先、末字节填充为零；自描述记录另需保存位数。 | present | exported | experimental | SRC,TEST,MIRI,M32,MBE | SEQ-STORAGE | SAFE-BITVEC |
| bitvec.absent | `atomic / rank-select / proxy indexing` | 全部 | 本包不提供这些能力；无按地址查询余量的入口。 | absent | not-exported | n/a | SRC | n/a | n/a |

| evidence_id | source | kind | target | command | revision | result |
|---|---|---|---|---|---|---|
| PAPI-ON | `tests/traits-contract/examples/panic_surface.rs`；`scripts/check-panic-surface.py` | compile | x86_64-unknown-linux-gnu | `python3 scripts/check-panic-surface.py`（仅 bitvec + panic-api 的独立调用） | 0c1144969db0fb8a5b3da7dbac82a5cf4e50ac64 | pass |
| PAPI-OFF | `tests/traits-contract/examples/panic_surface.rs`；`scripts/check-panic-surface.py` | compile-fail | x86_64-unknown-linux-gnu | `python3 scripts/check-panic-surface.py`（仅 bitvec，逐调用核对 E0599） | 0c1144969db0fb8a5b3da7dbac82a5cf4e50ac64 | pass |
| PAPI-RUN | `crates/allocx-bitvec/tests/panic_api.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked --offline --all-features -p allocx-bitvec --test panic_api` | 0c1144969db0fb8a5b3da7dbac82a5cf4e50ac64 | pass |
| PAPI-TRAIT-ON | `tests/traits-contract/examples/iterator_standard.rs`；`scripts/check-fallible-traits.sh` | compile | x86_64-unknown-linux-gnu | `sh scripts/check-fallible-traits.sh`（bitvec + panic-api） | 0c1144969db0fb8a5b3da7dbac82a5cf4e50ac64 | pass |
| PAPI-TRAIT-OFF | `tests/traits-contract/examples/iterator_standard.rs`；`scripts/check-fallible-traits.sh` | compile-fail | x86_64-unknown-linux-gnu | `sh scripts/check-fallible-traits.sh`（禁用时两个 trait 均拒编；启用时无 A: Default 仍拒绝默认收集） | 0c1144969db0fb8a5b3da7dbac82a5cf4e50ac64 | pass |
| SRC | `crates/allocx-bitvec/src/lib.rs`；`crates/allocx-bitvec/src/traversal.rs` | source-only | 源码 | n/a | 81bff84a169fefe8d7a384ff9c8fdde50eb9bd15 | unknown |
| TEST | `crates/allocx-bitvec/tests/bits.rs`；`crates/allocx-bitvec/tests/grants.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx-bitvec --lib --tests` | 81bff84a169fefe8d7a384ff9c8fdde50eb9bd15 | pass |
| MIRI | `crates/allocx-bitvec/tests/grants.rs` | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked -p allocx-bitvec --lib --tests` | 81bff84a169fefe8d7a384ff9c8fdde50eb9bd15 | pass |
| SERDE | `crates/allocx-bitvec/tests/serde_values.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx-bitvec --features serde --test serde_values` | 08681ecaeb7c | pass |
| M32 | `crates/allocx-bitvec/tests/bits.rs` | miri | i686-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked --target i686-unknown-linux-gnu -p allocx-bitvec --test bits` | 81bff84a169fefe8d7a384ff9c8fdde50eb9bd15 | pass |
| MBE | `crates/allocx-bitvec/tests/bits.rs` | miri | s390x-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked --target s390x-unknown-linux-gnu -p allocx-bitvec --test bits` | 81bff84a169fefe8d7a384ff9c8fdde50eb9bd15 | pass |
| CROSS | `crates/allocx/Cargo.toml`；`crates/allocx-bitvec/src/lib.rs` | compile | thumbv6m-none-eabi | `cargo check -p allocx --no-default-features --features bitvec --target thumbv6m-none-eabi` | 81bff84a169fefe8d7a384ff9c8fdde50eb9bd15 | pass |

严格来源解释执行对较小的随机/穷举子集与真实引擎进行检查；无原子 32 位目标为交叉编译而非原生运行。
Miri 在 i686（32 位）与 s390x（64 位大端）解释执行各 5 项语义测试，含独立编码向量与上游位序转换；不是这些架构的原生硬件执行。
上游 `bit-vec=0.10.1` 是固定开发对照，不出现在生产依赖图。详见[基准协议](../benchmarks/README.md)。


## 冻结实现的 small 筛查

比较对象是 `bit-vec=0.10.1` 而非标准库。home-7950x、Rust 1.100.1、CPU14，代码
`0c5925a`；3 个种子各 8 对，A/A、X/X 的 34 个对照均稳定。按候选/比较端的
95% 配对区间上界 < 1.05 筛查，27/34 项符合，7 项明确较慢；这不是跨机器的速度承诺。
4099 位、1% 命中下的置位索引遍历为 0.019×（两种字宽）；50% 命中为 0.731×。同宽
`usize` 的 4099 位 count 为 1.002–1.010×，随机读近乎相同。LSB0 输出 0.136×/0.156×
包含上游从 MSB0 转换及双方结果分配，不能归为原始内存吞吐。慢项依次为：

| 负载 | 相对 u32 | 相对 usize |
|---|---:|---:|
| 随机改位 | 1.247× | 1.120× |
| 整字对齐追加 | 1.099× | 1.127× |
| W−1 偏移追加 | 0.699×（较快） | 1.201× |
| 从空推入一位 | 1.057× | 1.057× |

真实 Slab 下 16 B 原请求分别授权 16、17、29 B，而完整字只容纳 128、128、192 位；
访问配额拒绝第 193 位后，保留 16 B 原请求，归还时两项计账清零。该示例槽步长 32 B、
已保留 Slab 页 256 B，不能解读成进程峰值。精确 HostSystem 的 4099 位流式填充
1 次初发、5 次续签，最终 1024 B，默认替换共映射 992 B 活字，旧新请求同时存活的
最高量为 1536 B。已知长度一次请求 520 B，随后相同填充没有续签和搬移。该机
`BitVec<HostSystem>` 句柄 48 B，上游两个对照均 32 B。保留安全字循环，未引入 SIMD。
