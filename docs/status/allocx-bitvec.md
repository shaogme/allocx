# `allocx-bitvec`：稠密位序列

默认生产路径只依赖 Core 和 Vec；启用 serde 增加不要求 alloc 的 Serde。无生产全局分配器，不要求原子指令、SIMD 或额外特性。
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
| bitvec.stream-v2 | `TryFromIterIn / TryExtend<bool> / try_from_iter_with_reserve_in` | 基础 | 默认在 next 后才给首个待写位预留并逐项提交；显式预检拒签不调用 next，流中拒签返还失败位和其后尾流。 | present | exported | experimental | BIT-NEW,BIT-X64,BIT-32,BIT-BE | COLL-STREAM,CORE-RECOVERY | SAFE-BITVEC |
| bitvec.range-copy | `try_extend_from_within / BitRangeError` | 基础 | 半开区间按调用前的逻辑值复制；先检查区间和位数，再一次预留，拒签不变。 | present | exported | experimental | BIT-NEW,BIT-X64,BIT-32,BIT-BE | SEQ-STORAGE,CORE-RECOVERY | SAFE-BITVEC |
| bitvec.queries | `set / toggle / and_not_assign / intersects / is_subset / is_disjoint / first_one / last_one / count_zeros / Ones::next_back` | 基础 | 先验证同一大小的位宇宙；toggle 回传新值。双端置位迭代不提前假定确切剩余数。 | present | exported | experimental | BIT-NEW,BIT-X64,BIT-32,BIT-BE | SEQ-STORAGE | SAFE-BITVEC |
| bitvec.lsb-policy | `byte_len / try_from_lsb0_bytes_with_policy_in / BitBufferLengthError` | 基础 | 先校验恰长与填充，再按策略发票；输出错只含预期与实际字节数。 | present | exported | experimental | BIT-NEW,BIT-X64,BIT-32,BIT-BE | SEQ-STORAGE | SAFE-BITVEC |
| bitvec.wire-v2 | `wire_v2_into / BitWireV2 / BitVecDeserializeSeed::bounded / unbounded / decode / Finish` | serde | 本体仍写 v1；显式视图借调用方的工作区写 bytes。结构化错误区分格式、协议、储存与最终收窄。 | present | exported | experimental | BIT-NEW,BIT-X64,BIT-32,BIT-BE | COLL-ADAPTER | SAFE-BITVEC |
| bitvec.panic-construct | `from_elem_in / extend_bits_from / from_lsb0_bytes_in` | panic-api | 只调用一次可恢复入口，panic 不携带载荷；LSB0 长度与填充原因不同。 | present | exported | experimental | BIT-NEW,BIT-X64,BIT-32,BIT-BE | COLL-ADAPTER,CORE-RECOVERY | SAFE-BITVEC |
| bitvec.absent | `atomic / rank-select / proxy indexing` | 全部 | 本包不提供这些能力；无按地址查询余量的入口。 | absent | not-exported | n/a | SRC | n/a | n/a |

| evidence_id | source | kind | target | command | revision | result |
|---|---|---|---|---|---|---|
| BIT-NEW | `crates/allocx-bitvec/tests/mutation.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked --offline -p allocx-bitvec --all-features` | 4350befcce1323d5a02318bb66edf5e1e920ce4e | pass |
| BIT-X64 | `crates/allocx-bitvec/tests/serde_values.rs` | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test -p allocx-bitvec --all-features --lib --tests --target x86_64-unknown-linux-gnu` | 4350befcce1323d5a02318bb66edf5e1e920ce4e | pass |
| BIT-32 | `crates/allocx-bitvec/tests/bits.rs` | miri | i686-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test -p allocx-bitvec --all-features --lib --tests --target i686-unknown-linux-gnu` | 4350befcce1323d5a02318bb66edf5e1e920ce4e | pass |
| BIT-BE | `crates/allocx-bitvec/tests/serde_values.rs` | miri | s390x-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test -p allocx-bitvec --all-features --lib --tests --target s390x-unknown-linux-gnu` | 4350befcce1323d5a02318bb66edf5e1e920ce4e | pass |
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

## 接口迁移

`BitBuildError` 仍区分 `None` 和 `Some(bit)`。默认构造不再借 Iterator 的 size_hint 预检，因此
原先可能得到空 partial 的代码现在可能得到非空的成功前缀。只有清楚要先申请多少位时才用
`try_from_iter_with_reserve_in(input, initial_bits, policy, allocator)`，此入口的 policy 对后续增长同样有效。

`write_lsb0_bytes` 只报 `BitBufferLengthError`，不再把分配、填充当作输出错误。
`BitBytesError::Length { expected, actual }` 的输入匹配改为 `BitBytesError::Length(e)`。
Serde 读取从 `new(a).with_bit_limit(n)` 迁往 `bounded(a, n)`；无界必须写明 `unbounded(a)`。
`Keep` 保留最后一张票；`ExactWords` 明确收窄到完整活字，失败时不返回部分值。
`BitDecodeError::Format` 包含格式库本身的失败，调用方还需自己校验文档已读完。详见
[AX-1012 候选及 v2 线形](../decisions/AX-1012-bitvec-stream-wire.md)。上节相对上游的旧测量不代表本轮改动的收益。


## 本轮改动相对前版的验收

A = `4ce55fc`，实测 B = `2ddcaae5c81bec1f9bbad81b2fbafb42c5289602`（下方列出与最终 lint 修订的独立核验）。本节比较两个 allocx 实现；不使用上节的上游比值代替。home-7950x（Ryzen 9 7950X），Rust 1.100.1，x86_64 GNU，固定 CPU14。
五个种子 11/23/37/53/71；每个种子 2 对 A/A、2 对 B/B、4 对反平衡 A/B；每臂至少 24 ms，控制超限或跨保护线就额外复测一次（72 ms、成对样本倍增）。按种子及配对顺序分层重采样。先要求两项控制区间落在 [0.95,1.05]；B/A 上界 <1 才记加速，上界 <1.05 才通过保护。控制噪声不是确认回退。绝对耗时的新接口不赋予相对倍数。

67 个可比负载：54 项确认加速，9 项未确认加速但通过保护，2 项确认超过保护线，0 项区间跨线，2 项同实现对照超限；另有 27 个 B 独有负载。以下列出典型结果以及全部未通过保护的格（不能从好看的子集推断整体）。

| 负载 | B/A 中位数 [95% 配对区间] | 结果 |
|---|---|---|
| `all-first` | 0.033 [0.033, 0.033] | 确认加速 |
| `all-full` | 0.573 [0.572, 0.573] | 确认加速 |
| `append-med-0` | 0.872 [0.859, 0.884] | 确认加速 |
| `append-med-1` | 0.722 [0.722, 0.723] | 确认加速 |
| `bytes-read` | 0.211 [0.210, 0.212] | 确认加速 |
| `ones-count-dense` | 0.036 [0.036, 0.036] | 确认加速 |
| `ones-count-sparse` | 0.830 [0.815, 0.831] | 确认加速 |
| `ones-count-zero` | 0.835 [0.834, 0.836] | 确认加速 |
| `wire-v1-cbor-dec-random` | 1.008 [1.007, 1.011] | 通过保护 |
| `wire-v1-json-enc-random` | 0.870 [0.863, 0.876] | 确认加速 |
| `all-middle` | 0.337 [0.322, 0.346] | 对照超限 |
| `bytes-write` | 1.128 [1.127, 1.128] | 确认回退 |
| `iter-jump` | 1.084 [1.081, 1.087] | 确认回退 |
| `ones-last-zero` | 0.568 [0.567, 0.582] | 对照超限 |

**范围。** 正常使用时可内联的读、改、预留推入与强制禁止内联的诊断不能混合。后者包含调用边界与布局；即使正常路径指令相同，时间结果也不能作废。4099 位的热点结果不外推到所有长度。双端 Ones 在 x86_64 由 32 增至 40 B，在 i686 由 16 增至 20 B；Iter 保持 32/16 B。新接口的可用位均以完整可访问的机器字为界，不以占用字节替代授权。

**Wire。** 512 字节随机位串，CBOR v1 为 981 B、显式 v2 为 520 B。v2 编码工作区是调用方另外提供的 512 B；这不是无代价的额外空间。JSON 对上述两个版本均可能得到数组，不能把它当支持原生 bytes 的格式。150 份独立分配审计分别核对活票和还票，v1 的两版编码长度相等。

**本地验证。** 单 crate 的基础、Serde、panic-api、全部特性分别通过 29/37/32/40 项；工作区默认及全特性分别通过 1074/1433 项，Graph 全特性 40 项。严格来源 Miri 在 x86_64、i686、s390x 大端分别解释执行 39/39/38 项。六条额外交叉编译不计为目标机原生实跑。无隐式堆链接、表面隔离、Clippy、rustdoc、文档历史与组合校验另行通过。测试结果是本地结果，不是远端 CI 状态。

可重跑仓库维护的上游对照（不改 Git；审计同命令选 `--part audit --lanes space,failure`，并给独立输出目录）：

```sh
python3 scripts/bench.py run -p allocx-bitvec --bench bitvec_ops --variant packed \
  --part timing --lanes timing --size small --cpu 14 --seed 11,23,37,53,71 \
  --pairs 20 --batch-ms 20 --lock "$HEAVY_LOCK" --out "$OUT"
python3 scripts/bench.py verify --input "$OUT"
```

跨提交的 94 格是独立的一次性实验，不是上述上游基准的输出。机器上的源码快照、驱动、每臂退出码、原始 CSV、控制区间和独立校验均另存；未将构建产物提交入库。

### 补充保护项（不计入上述 67 格）

| 组 | 负载 | A → B（ns/次） | B/A [95% 区间] | 判定 |
|---|---|---:|---|---|
| 独立调用边界 | `hot-push` | 83.37 → 94.01 | 1.142 [1.131, 1.156] | 确认回退 |
| 独立调用边界 | `inline-get` | 24.26 → 24.63 | 1.015 [1.014, 1.016] | 通过保护 |
| 独立调用边界 | `inline-push` | 33.21 → 33.06 | 0.996 [0.965, 1.022] | 通过保护 |
| 独立调用边界 | `inline-replace` | 121.93 → 122.80 | 1.003 [0.989, 1.013] | 通过保护 |
| 计数尺寸与密度 | `ones-count-dense-tiny7` | 1.60 → 1.83 | 1.182 [1.150, 1.204] | 确认回退 |
| 计数尺寸与密度 | `ones-count-sparse` | 21.70 → 20.32 | 0.950 [0.933, 0.969] | 对照超限 |
| 计数尺寸与密度 | `ones-count-sparse-tiny323` | 2.51 → 2.24 | 0.902 [0.886, 0.932] | 对照超限 |
| 计数尺寸与密度 | `ones-count-zero-tiny7` | 0.90 → 1.34 | 1.500 [1.500, 1.501] | 确认回退 |

实际计时基于 `2ddcaae5c81bec1f9bbad81b2fbafb42c5289602`。后续 lint 修订只改测试和注释/空行；同路径分别全新编译，并对完整矩阵、热点诊断、短计数及仓库 packed 的四对 release ELF 逐字节验证一致。没有把重新编译写成重新计时。

官方对照的 44 个时间项均取得有效控制（37 pass、6 slow、1 open）；4 个空间/拒绝审计独立复核。它们是与上游两种字宽的对照，不能当作本改动的 5% 保护判定。
