# allocx-hasher：按输入选择，表不替调用方选

普通应用面对不可信键时优先使用标准库 RandomState。此包不替代 Rust Hash/Hasher/BuildHasher，不改变表内冲突策略。
XXH3 返回约定版本的摘要；其他接口的输出不应作为跨版本/平台存储格式。种子、路由、失败及所有权见[现行散列规范](../spec/hash.md#HASH-IDENTITY)。`allocx::hasher` 不要求同时启用 `allocx::hash`。

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| trusted | `FoldBuild / Fx2Build` | Fx2 只在 64 位 | 给可信短键显式传种子；整数批量与逐一用同一 builder 写入一致。不在 32 位截断成通用 builder。 | present | exported | experimental | SRC,TEST | HASH-IDENTITY | n/a |
| keyed | `Sip13Build / Sip24Build / SeedError` | 可选 os-seed | 注入失败、短填充或系统来源错误均不签发 builder；不打印 key，也不回退到弱来源。 | present | exported | experimental | SRC,TEST | HASH-IDENTITY | n/a |
| bytes | `Xxh3Bytes / Xxh3Backend` | 可选 simd | 仅完整字节串，无 Hash trait framing。显式宽路径必须达到独立资格，种子和阈值不改变结果。 | present | exported | experimental | SRC,KAT | HASH-IDENTITY | SAFE-SIMD |
| batch | `Fx2Batch / Fx2Backend / BatchError` | 64 位，可选 simd | 输出长度不符先拒绝；每个键独立取其散列，输出顺序不变。F+DQ 与 F、BW 不等价。 | present | exported | experimental | SRC,TEST | HASH-IDENTITY | SAFE-SIMD |
| ah | `AHashPortableBuild / AHashAesBuild` | 可选 ahash，AES 需 simd 与 x86_64 | 优先显式类型，分开绑定软件与硬件算法。AES 未获凭证则不创建；二者输出不必相等。 | present | exported | experimental | SRC,TEST | HASH-IDENTITY | SAFE-SIMD |

| evidence_id | source | kind | target | command | revision | result |
| --- | --- | --- | --- | --- | --- | --- |
| SRC | `crates/allocx-hasher/src/lib.rs`；`crates/allocx-hasher/Cargo.toml` | source-only | 源码 | n/a | 767a7fe95c700795edba399f2c36a7e84ec68b844f07560c1e8c491ba0ae50bb | unknown |
| TEST | `crates/allocx-hasher/tests/builders.rs`；`crates/allocx-hasher/tests/ahash_modes.rs`；`crates/allocx-hasher/tests/fx2_batch.rs`；`crates/allocx-hasher/tests/collections_contract.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked --offline -p allocx-hasher --all-features` | 767a7fe95c700795edba399f2c36a7e84ec68b844f07560c1e8c491ba0ae50bb | pass |
| KAT | `crates/allocx-hasher/tests/xxh_vectors.rs`；`crates/allocx-hasher/tests/xxh_guard.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked --offline --release -p allocx-hasher --all-features --test xxh_vectors --test xxh_guard` | 767a7fe95c700795edba399f2c36a7e84ec68b844f07560c1e8c491ba0ae50bb | pass |

## 单机筛选（不是跨 CPU 的默认阈值）

在 Ryzen 9 7950X 的同一物理执行环境中单独占用 CPU14，3 seed、24 对，最短 20 ms/臂，基准驱动包含同实现对照。只替换同一 Swiss 表的 builder，从 Sip13 换到 foldhash，标量的命中/未命中为 0.341/0.459 倍，SSE2 为 0.277/0.334 倍；固定 foldhash 与 std 比时两组仍为 2.014/2.776 倍和 1.529/1.775 倍。工作集为 3,580 个 u64、读预构造表，不能外推到所有键、负载或敌意输入。Rapid 预检未复现旧 6–9 倍异常，但没有足够优势晋升；本包不提供该 builder。

显式预绑定的 Fx2 宽批次以逐个 u64 输出为参照：1、4、8、32、256 键中位数分别为 2.001、1.431、0.835、0.460、0.213 倍。16 键约 0.589 倍，但同实现对照有噪声，不判定。单键应保留内联入口，而不是为了 SIMD 支付批量调度代价。被绑定的 SSE2 XXH3 热字节路径相对同种子的 portable 在 256 B、4 KiB、64 KiB 为 0.879、0.900、0.861 倍。这里不测冷内存，不据此挑选 AVX-512 阈值。该轮计时的原始执行文件单独封存；后续风格整理移动了私有 Fx2 叶位置，标准化指令序列一致。这些是筛选值，不是从最终提交重新编译后重复测得的数字。

最终产品的短窗另检验了两种种子及超过本核末级缓存的 128 MiB 工作集，并计入每次重绑、非连续整数的收集与写回。64 KiB 消息顺序或打乱扫描时，AVX2 与 AVX-512F 各自相对 portable 为 0.645–0.766 倍，不是两条宽路径之间的直接比值。非零种子的热 256 B 下，这两条宽路径为 1.041/1.025 倍，未超过 ±5% 判别带。Fx2 含收集和写回时 F+DQ 的 8/64/512 键为 1.654/0.862/1.189 倍；没有给现有 HashMap 伪造预散列查询接口。该补测 9 个交错对照组，部分臂低于 20 ms，属于独立的单机短窗筛选，不替代上面的主协议或证实跨平台阈值。

硬件资格是可执行性的必要条件，不是更快的承诺。本轮仅一台微架构；未验证的宽阈值默认不晋升。Rapid、wyhash、Fx1、SplitMix64、Identity 保留作实验对照，不作为稳定构造器。无序表没有通过此 crate 获得额外的存储权限或获取随机源的副作用。

实表契约测试另含自定义键与借用 str、等价替换、两种分配点拒绝后的可恢复性。显式 FoldBuild 在本机为 8 B，与同等上游 builder 组成的 Swiss Map 等大（80 B），未引入每表分派字段。独立无全局堆消费者覆盖便携入口，实际种子获取仍需显式选择。

证据表的 revision 是两包跟踪文件逐项 SHA-256 清单的 SHA-256（路径按字典序）。
