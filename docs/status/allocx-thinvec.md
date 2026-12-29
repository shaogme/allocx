# allocx-thinvec：内联保留分配域，实际分配才带头

`no_std`、默认无 feature，生产只依赖 `allocx-core`。门面用 `allocx::thinvec` 显式选择。
一个机器字记录“无块 / 块头指针”或 ZST 的逻辑计数，A 另占它真实所需的空间。
不是整个对象总为一字，更不保证 Option 等大、兼容 Gecko 或与 std Vec 互换。
设计是普通 Vec 的备选，未替换普通 Vec，也不据此更改既有规范的批准状态。

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| thinvec.serde | `ThinVec::serialize / ThinVecDeserializeSeed` | feature = "serde" | 本体与 Vec 使用同一元素序列；不传块头或授权容量。 | present | exported | unspecified | SERDE | COLL-ADAPTER | n/a |
| thinvec.new | `ThinVec / new_in / try_with_capacity_in / try_with_capacity_with_policy_in / allocator` | 基础 | 在完整分配域内申请；空态与 ZST 不申请。 | present | exported | experimental | SRC,RUN,TARGET | COLL-HANDLE,CORE-CAPABILITY | SAFE-THINVEC |
| thinvec.observe | `len / is_empty / requested_capacity / usable_capacity / spare_capacity / granted_bytes / requested_bytes / allocation_request / as_slice / as_mut_slice` | 基础 | 票字节含头及对齐；实际元素容量仅算完整槽，不是物理 slack。 | present | exported | experimental | SRC,RUN,MIRI | SEQ-STORAGE,C5 | SAFE-THINVEC |
| thinvec.write | `try_reserve / try_reserve_with / try_push / try_push_with / try_push_reserved / try_extend / try_extend_with` | 基础 | 已知数量用 KNOWN，流式增长用 GROW。显式策略控制新票，无须时不续签；拒绝交回单项并保留前缀。 | present | exported | experimental | RUN,MIRI | CORE-RECOVERY,COLL-STREAM | SAFE-THINVEC |
| thinvec.panic-capacity | `ThinVec::with_capacity_in / reserve / push` | panic-api | 构造与增长使用原块头及授权策略。申请拒绝转 panic，成功仍按原布局归还；push 拒绝不返原值。 | present | exported | experimental | PAPI-ON,PAPI-RUN | COLL-ADAPTER,SEQ-STORAGE,CORE-RECOVERY | SAFE-THINVEC |
| thinvec.panic-stream | `Extend<T> / FromIterator<T> for ThinVec<T,A>` | panic-api, FromIterator 另需 A: Default | 在已有域追加并可保留前缀；默认收集仅采用调用方选择的 A。失败不交回恢复包；ZST 仍按逻辑长度，不经普通 Vec 中转。 | present | exported | experimental | PAPI-RUN,PAPI-TRAIT-ON | COLL-ADAPTER,COLL-STREAM | SAFE-THINVEC |
| thinvec.panic-additions-off | `ThinVec::with_capacity_in / reserve / push；Extend<T> / FromIterator<T>` | 未启用 panic-api | 仍提供独立的 try 构造和 TryExtend / TryFromIterIn。 | present | not-exported | experimental | PAPI-OFF,PAPI-TRAIT-OFF | COLL-ADAPTER | SAFE-THINVEC |
| thinvec.edit | `pop / clear / truncate / try_clone_in / try_shrink_request / try_shrink_exact` | 基础 | clear 保留存储；显式缩空归还。收窄授权可以提高精确请求，拒绝时原票有效。 | present | exported | experimental | SRC,RUN,MIRI | SEQ-STORAGE,COLL-UNWIND | SAFE-THINVEC |
| thinvec.iter | `IntoIterator / IntoIter / Deref / DerefMut` | 基础 | 借用迭代走已初始化切片；独占迭代持原分配域和唯一未读区间，可双端消费。 | present | exported | experimental | RUN,MIRI,TAG | SEQ-STORAGE,COLL-UNWIND | SAFE-THINVEC |
| thinvec.traits | `AllocatorAware / NewIn / TryWithCapacityIn / TryReserve / TryPush / TryExtend / TryFromIterIn / TryCloneIn` | 基础 | 不隐式选择分配器。流式构造可恢复部分容器、失败项和余下迭代器。 | present | exported | experimental | RUN,PACKAGE | CORE-CAPABILITY,COLL-STREAM | SAFE-THINVEC |
| thinvec.map | `try_map_in / try_map_with_policy_in / TryMapIn / MapBuildError` | 基础 | 目标块头与 U 的组合布局一次预留；授权上限包括头部；无 Vec 中转，活项逐次提交。 | present | exported | experimental | CAPMAP,CAPMIRI | CORE-RECOVERY,COLL-UNWIND | SAFE-THINVEC |
| thinvec.absent | `Gecko ABI / raw-parts interop / global allocator fallback` | 全部 | 不暴露头，不根据指针或容量重建活票。 | absent | not-exported | n/a | SRC | n/a | n/a |

## 验证

| evidence_id | source | kind | target | command | revision | result |
| --- | --- | --- | --- | --- | --- | --- |
| CAPMAP | `crates/allocx-thinvec/tests/map_in.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked --workspace --all-features` | 79ece54e220eabb845ed956b34fb6e850c2dc995 | pass |
| CAPMIRI | `crates/allocx-thinvec/tests/map_in.rs` | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked -p allocx-thinvec -p allocx-deque --test map_in` | 79ece54e220eabb845ed956b34fb6e850c2dc995 | pass |
| PAPI-ON | `tests/traits-contract/examples/panic_surface.rs`；`scripts/check-panic-surface.py` | compile | x86_64-unknown-linux-gnu | `python3 scripts/check-panic-surface.py`（仅 thinvec + panic-api 的独立调用） | 0c1144969db0fb8a5b3da7dbac82a5cf4e50ac64 | pass |
| PAPI-OFF | `tests/traits-contract/examples/panic_surface.rs`；`scripts/check-panic-surface.py` | compile-fail | x86_64-unknown-linux-gnu | `python3 scripts/check-panic-surface.py`（仅 thinvec，逐调用核对 E0599） | 0c1144969db0fb8a5b3da7dbac82a5cf4e50ac64 | pass |
| PAPI-RUN | `crates/allocx-thinvec/tests/panic_api.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked --offline --all-features -p allocx-thinvec --test panic_api` | 0c1144969db0fb8a5b3da7dbac82a5cf4e50ac64 | pass |
| PAPI-TRAIT-ON | `tests/traits-contract/examples/iterator_standard.rs`；`scripts/check-fallible-traits.sh` | compile | x86_64-unknown-linux-gnu | `sh scripts/check-fallible-traits.sh`（thinvec + panic-api） | 0c1144969db0fb8a5b3da7dbac82a5cf4e50ac64 | pass |
| PAPI-TRAIT-OFF | `tests/traits-contract/examples/iterator_standard.rs`；`scripts/check-fallible-traits.sh` | compile-fail | x86_64-unknown-linux-gnu | `sh scripts/check-fallible-traits.sh`（禁用时两个 trait 均拒编；启用时无 A: Default 仍拒绝默认收集） | 0c1144969db0fb8a5b3da7dbac82a5cf4e50ac64 | pass |
| SRC | `crates/allocx-thinvec/src/lib.rs`；`crates/allocx-thinvec/src/storage.rs` | source-only | 源码 | n/a | 9e32896c2bcbe52c78c868f261bcb38b79a8f174 | unknown |
| RUN | `crates/allocx-thinvec/tests/sequence.rs`；`crates/allocx-thinvec/tests/grants.rs`；`crates/allocx-thinvec/src/storage.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx-thinvec --lib --tests` | 9e32896c2bcbe52c78c868f261bcb38b79a8f174 | pass |
| TAG | `crates/allocx-thinvec/src/lib.rs` | compile-fail | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx-thinvec --doc` | 9e32896c2bcbe52c78c868f261bcb38b79a8f174 | pass |
| SERDE | `crates/allocx-thinvec/tests/serde_values.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx-thinvec --features serde --test serde_values` | 08681ecaeb7c | pass |
| MIRI | `crates/allocx-thinvec/src/storage.rs`；`crates/allocx-thinvec/tests/grants.rs`；`crates/allocx-thinvec/tests/sequence.rs` | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked -p allocx-thinvec --lib --tests` | 9e32896c2bcbe52c78c868f261bcb38b79a8f174 | pass |
| TARGET | `crates/allocx/Cargo.toml`；`crates/allocx/src/lib.rs` | compile | thumbv6m-none-eabi | `cargo check --locked -p allocx --no-default-features --features thinvec --target thumbv6m-none-eabi` | 9e32896c2bcbe52c78c868f261bcb38b79a8f174 | pass |
| PACKAGE | `crates/allocx-core/Cargo.toml`；`crates/allocx-thinvec/Cargo.toml` | packaged | x86_64-unknown-linux-gnu | `cargo package --offline --locked -p allocx-core -p allocx-thinvec` | 9e32896c2bcbe52c78c868f261bcb38b79a8f174 | pass |

13 个库与集成用例覆盖组合布局上界、ZST 最大逻辑计数、回滚、搬迁、真实 Buddy/Slab、
双轴 Quota、原 shard 归还、Clone/Drop 展开和随机序列；另有四个借用或自动 trait
负向编译用例。严格来源 Miri 分别使用 Stacked Borrows 与 Tree Borrows，不能替代
[块外交还证明](../safety/thinvec.md#SAFE-THINVEC)。Thumb 是交叉构建，不是 32 位原生运行。
归档保留源码和文档用例；仅依赖本工作区路径的集成和基准用例从仓库运行，不进入
归档。开发态才使用上游 `thin-vec = "=0.2.21"`。


## 本机 small：按布局选择，不是更快的通用 Vec

Ryzen 9 7950X、CPU 14、Rust 1.100.1，3 个种子各 8 个 AX 对，每侧有效批次至少
10 ms。15 格 AA/XX 对照均满足保护区间，6 格 pass、9 格 slow。下表列出所有格；
时间比是整对的比，不是表中两个中位数相除。除 long-scan 每个 u64 为一单位外，
绝对时间是 ns/宿主。空构造等计时不包含析构；读/移动/静态与动态调用均按登记工作负载分别解释。

| 负载 | 参考 | 参考 ns | ThinVec ns | 配对 X/A [95%] | 判读 |
| --- | --- | ---: | ---: | ---: | --- |
| cleared-len | allocx-vec | 0.371 | 0.367 | 0.990 [0.989, 0.991] | pass |
| clone | allocx-vec | 8.101 | 7.636 | 0.939 [0.939, 0.947] | pass |
| dense-sixteen | allocx-vec | 18.413 | 22.848 | 1.258 [1.251, 1.261] | slow |
| dynamic-grow | allocx-vec-dyn | 38.695 | 47.882 | 1.234 [1.225, 1.248] | slow |
| empty | allocx-vec | 1.944 | 2.453 | 1.261 [1.259, 1.304] | slow |
| grow | allocx-vec | 40.019 | 55.914 | 1.391 [1.385, 1.397] | slow |
| half-four | allocx-vec | 8.879 | 8.802 | 0.994 [0.990, 1.001] | pass |
| long-scan | allocx-vec | 0.053 | 0.096 | 1.805 [1.797, 1.811] | slow |
| move | allocx-vec | 1.947 | 0.988 | 0.508 [0.507, 0.508] | pass |
| pop | allocx-vec | 2.180 | 2.614 | 1.198 [1.197, 1.200] | slow |
| random-len | allocx-vec | 1.082 | 1.082 | 1.001 [1.000, 1.002] | pass |
| reserved | allocx-vec | 15.661 | 16.879 | 1.076 [1.073, 1.085] | slow |
| sparse-one | allocx-vec | 2.813 | 3.722 | 1.363 [1.355, 1.370] | slow |
| upstream-grow | thin-vec-0.2.21 | 46.261 | 55.830 | 1.205 [1.198, 1.212] | slow |
| upstream-len | thin-vec-0.2.21 | 1.086 | 1.083 | 0.997 [0.996, 0.998] | pass |

单一 64 KiB Buddy 根、100 个有一字节 tag 的宿主，使用同种借用端点。下表只加
宿主 stride 和真实占用的 Buddy order，不重复加入 Q 或 G，不是系统 RSS：

| u64 负载 | 普通 Vec | ThinVec | 差额 |
| --- | ---: | ---: | ---: |
| 10 个有块，每块 1 项 | 5,760 B | 3,040 B | −47.2% |
| 50 个有块，每块 4 项 | 7,200 B | 8,800 B | +22.2% |
| 90 个有块，每块 16 项 | 17,120 B | 25,440 B | +48.6% |

目标稀疏宿主确实节省整体体积，但不能推广到所有宿主密度。根的保留量三格、两方均为
65,536 B，不等于活动占用。零大小分配端点的句柄在本目标为 8 B（普通 Vec 为 40 B），
引用端点 16 对 48 B，动态引用 24 对 56 B；`Option<ThinVec<u64,ZstEndpoint>>`
实测 16 B 而非 8 B。高对齐及 24 B 元素的稀疏格均为 4,960 对 6,880 B。

补充的 256 个 u64 顺序追加轨迹，Buddy 的 ThinVec 签发 6 次（初发 1 + 续签 5），
旧值变地址时的活 payload 合计 3,768 B，末次 Q/G 为 2,056/4,096 B；
普通 Vec 签发 7 次、2,016 B、Q/G=2,048/2,048 B。限制精确授权后两方都签发 7 次。
Slab 192 B 的同一槽中分别成功追加 19 和 24 个元素，下一项均被退回；
严格原票仍由原域归还。小存储或配额应比较总票和拒绝点，不只看是否减少一次续签。
Mozilla 参考使用自己原生的 realloc，物理复制或分配器内部搬移不可由公开容量查询推出。
