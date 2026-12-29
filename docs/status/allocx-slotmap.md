# `allocx-slotmap`：直接世代槽表

`no_std`、`forbid(unsafe_code)`，默认特性为空；只经 Core 与 Vec 取得存储。显式
`A: Release`，不要求 Clone、Default 或原子。在门面显式打开 `slotmap` 后通过
`allocx::slotmap` 使用，不打开同级 `allocx::vec`。上游 `slotmap=1.1.1` 只在开发态
作为直接算法比较，不作为兼容层或生产依赖。

这里描述 [AX-1008 候选](../decisions/AX-1008-slotmap.md)，不是现行规范批准。
普通键相对表内，实例之间不能作为独立 ID；一个键不保有任何分配权或值的借用。
索引不随增长而变，物理地址可变；空表可能保有曾暴露的槽历史。

| api_id | path | cfg | contract | implementation | exposure | maturity | evidence | clause | safety |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| slotmap.serde | `SlotMap::values_snapshot_v1 / SlotMapValuesSeed` | feature = "serde" | 显式版本化快照只传活值；目标重新签发键。槽号、世代、空洞及旧外部引用不传。 | present | exported | unspecified | SERDE,EXACT | COLL-ADAPTER | n/a |
| slotmap.new | `SlotMap / DefaultTag / new_in / with_key_in / try_with_capacity_in / try_with_capacity_and_key_in / NewIn / TryWithCapacityIn / AllocatorAware` | 基础 | 空构造不申请；预留至少指定次数，允许 excess；失败可消费 A。 | present | exported | experimental | SRC,RUN,TARGET | COLL-HANDLE,CORE-CAPABILITY | SAFE-SLOTMAP |
| slotmap.collect | `TryFromIterIn::try_from_iter_in / try_from_iter` | 基础；默认入口另需 A: Default | 值流逐项签发新键，不信 hint、不重放前缀，失败交回原表、实际 T（含 None 值）和尾流；不要求 K: Default。 | present | exported | experimental | CAPCOLLECT,CAPMIRI | COLL-STREAM,CORE-RECOVERY | SAFE-SLOTMAP |
| slotmap.keys | `MapKey / SlotKey / get / get_mut / get_pair_mut / SlotPairMut / MissingKey / contains_key` | 基础 | 范围、占用、世代都匹配才借入；双键按实参顺序判失效，同键只给一份可变引用；不同标签拒编，同标签异表可能命中。Copy/Eq/Hash 不要求 Tag 实现对应 trait。 | present | exported | experimental | SRC,RUN,TAG,EXACT,EXACT-MIRI | COLL-HANDLE | SAFE-SLOTMAP |
| slotmap.position | `SlotKey::slot_index / SlotMap::issued_slot_span` | 基础 | 只读临时数组下标和历史跨度，不鉴别存活或世代，不计未发放尾部。 | present | exported | experimental | SPAN | COLL-HANDLE | SAFE-SLOTMAP |
| slotmap.physical-entry | `entry_at_slot` | 基础 | 按物理槽查询当前的完整世代键和借用；空洞、退休、未发放槽返回 None；不能以槽号鉴别旧键。 | present | exported | experimental | CURSLOT | COLL-HANDLE | SAFE-SLOTMAP |
| slotmap.reserve | `try_reserve / try_reserve_with / TryReserve / ReservePolicy / Growth / GrantPolicy / ExactOnly` | 基础 | 按下一批插入数量预留，先算可复用洞，再算尾部。既有授权足够不重发。拒绝保留旧容量及状态；精确请求始终是归还票。 | present | exported | experimental | SRC,RUN,MIRI | CORE-RECOVERY,SEQ-STORAGE,C5 | SAFE-SLOTMAP |
| slotmap.observe | `len / is_empty / insertion_headroom / usable_slot_capacity / requested_bytes / granted_bytes` | 基础 | 记录的活项数、新增空间、总容量、请求和授权分别查询。最后的部分槽不计；退休槽不计可插入数。 | present | exported | experimental | SRC,RUN | SEQ-STORAGE | SAFE-SLOTMAP |
| slotmap.edit | `try_insert / try_insert_with_policy / try_insert_reserved / retain / PushError / ReserveError / remove / clear` | 基础 | 插入失败返原值；删除按世代匹配。非零世代到达上限后永久退休；清空前缀先提交再析构，不重置历史。 | present | exported | experimental | SRC,RUN,MIRI,EXACT,EXACT-MIRI | CORE-RECOVERY,COLL-UNWIND | SAFE-SLOTMAP |
| slotmap.panic-capacity | `SlotMap::with_capacity_in / with_capacity_and_key_in / reserve` | panic-api | 预留可插入数，使用指定 A 与支持的整槽余量；K 仍为所选键类型。拒绝转 panic，不发新键，旧块按原请求归还。 | present | exported | experimental | PAPI-ON,PAPI-RUN,PAPI-GRANT | COLL-ADAPTER,SEQ-STORAGE,CORE-RECOVERY | SAFE-SLOTMAP |
| slotmap.panic-insert | `SlotMap::insert` | panic-api | 成功返回 K（默认 SlotKey）；拒绝清理未发布值后 panic，不预耗世代。过期键查询/删除仍返回 Option。 | present | exported | experimental | PAPI-ON,PAPI-RUN | COLL-ADAPTER,CORE-RECOVERY,COLL-UNWIND | SAFE-SLOTMAP |
| slotmap.panic-additions-off | `SlotMap::with_capacity_in / with_capacity_and_key_in / reserve / insert` | 未启用 panic-api | 保留可恢复且返原值的 try_insert；不新增丢弃键的标准 Extend。 | present | not-exported | experimental | PAPI-OFF | COLL-ADAPTER | SAFE-SLOTMAP |
| slotmap.iter | `Iter / IterMut / iter / iter_mut / keys / values / values_mut / borrowed IntoIterator` | 基础 | 扫描历史高水位并跳过空、退休记录。双端、融合，二端共享精确剩余长度；不承诺插入顺序；可变项不相互重叠。 | present | exported | experimental | SRC,RUN,EXACT,EXACT-MIRI,EXACT32 | COLL-UNWIND | SAFE-SLOTMAP |
| slotmap.absent | `Dense / Secondary / ScopedMap / raw keys / preserving clone` | 全部 | 没有第二后端、附表、品牌、裸键恢复、保键序列化或保键克隆协议。 | absent | not-exported | n/a | SRC | n/a | n/a |

`entry_at_slot(index)` 是只读物理位置查询，最坏常数步，不是旧键的校验。
空、退休或超出历史长度的位置返回 None；活位置返回此时实际世代与值。同一位置复用后，
调用方必须重新核对完整键而不是槽号。它不读取未签发的预留尾部。

旧第三类型参数 Tag 迁移为 `SlotKey<Tag>`，或直接提供实现 `MapKey` 的包装键。构造器中的 tag 改为 key（Serde seed 同理）。

## 证据

| evidence_id | source | kind | target | command | revision | result |
| --- | --- | --- | --- | --- | --- | --- |
| CAPCOLLECT | `crates/allocx-slotmap/tests/collect.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx-slotmap --test collect` | 79ece54e220eabb845ed956b34fb6e850c2dc995 | pass |
| CAPMIRI | `crates/allocx-slotmap/tests/collect.rs` | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked -p allocx-slotmap -p allocx-hash --test collect --test default` | 79ece54e220eabb845ed956b34fb6e850c2dc995 | pass |
| EXACT | `crates/allocx-slotmap/tests/exact.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx-slotmap --all-features` | f3e3a4c5dec2027df7c5ffd4c3b58f63a8d2e753 | pass |
| EXACT-MIRI | `crates/allocx-slotmap/tests/exact.rs`；`crates/allocx-slotmap/src/iter.rs` | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked -p allocx-slotmap --all-features --lib --tests` | f3e3a4c5dec2027df7c5ffd4c3b58f63a8d2e753 | pass |
| EXACT32 | `crates/allocx-slotmap/tests/exact.rs` | miri | i686-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked -p allocx-slotmap --all-features --target i686-unknown-linux-gnu --test exact` | f3e3a4c5dec2027df7c5ffd4c3b58f63a8d2e753 | pass |
| PAPI-ON | `tests/traits-contract/examples/panic_surface.rs`；`scripts/check-panic-surface.py` | compile | x86_64-unknown-linux-gnu | `python3 scripts/check-panic-surface.py`（仅 slotmap + panic-api 的独立调用） | 0c1144969db0fb8a5b3da7dbac82a5cf4e50ac64 | pass |
| PAPI-OFF | `tests/traits-contract/examples/panic_surface.rs`；`scripts/check-panic-surface.py` | compile-fail | x86_64-unknown-linux-gnu | `python3 scripts/check-panic-surface.py`（仅 slotmap，逐调用核对 E0599） | 0c1144969db0fb8a5b3da7dbac82a5cf4e50ac64 | pass |
| PAPI-RUN | `crates/allocx-slotmap/tests/panic_api.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked --offline --all-features -p allocx-slotmap --test panic_api` | 0c1144969db0fb8a5b3da7dbac82a5cf4e50ac64 | pass |
| PAPI-GRANT | `crates/allocx-slotmap/tests/grants.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked --offline -p allocx-slotmap --features panic-api --test grants panic_conveniences_use_the_same_buddy_grant_and_exact_release` | 0c1144969db0fb8a5b3da7dbac82a5cf4e50ac64 | pass |
| SRC | `crates/allocx-slotmap/src/lib.rs`；`crates/allocx-slotmap/Cargo.toml` | source-only | 源码 | n/a | 0ddb7dc2f1cb5c255c94614911cec9ead3ad232e | unknown |
| SPAN | `crates/allocx-slotmap/tests/slotmap.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx-slotmap` | 950079b | pass |
| CURSLOT | `crates/allocx-slotmap/src/lib.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx-slotmap --lib last_generation_remains_usable_once_then_retires_forever` | c9236bdde3d6f4fffcc460b62482761b211e1256 | pass |
| SERDE | `crates/allocx-slotmap/tests/snapshot.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx-slotmap --features serde --test snapshot` | 08681ecaeb7c | pass |
| RUN | `crates/allocx-slotmap/src/lib.rs`；`crates/allocx-slotmap/tests/slotmap.rs`；`crates/allocx-slotmap/tests/grants.rs` | native | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx-slotmap --lib --tests` | 0ddb7dc2f1cb5c255c94614911cec9ead3ad232e | pass |
| TAG | `crates/allocx-slotmap/src/lib.rs` | compile-fail | x86_64-unknown-linux-gnu | `cargo test --locked -p allocx-slotmap --doc` | 0ddb7dc2f1cb5c255c94614911cec9ead3ad232e | pass |
| MIRI | `crates/allocx-slotmap/tests/slotmap.rs`；`crates/allocx-slotmap/tests/grants.rs` | miri | x86_64-unknown-linux-gnu | `MIRIFLAGS=-Zmiri-strict-provenance cargo +nightly miri test --locked -p allocx-slotmap --lib --tests` | 0ddb7dc2f1cb5c255c94614911cec9ead3ad232e | pass |
| TARGET | `crates/allocx/Cargo.toml`；`crates/allocx/src/lib.rs` | compile | thumbv6m-none-eabi | `cargo check --locked -p allocx --no-default-features --features slotmap --target thumbv6m-none-eabi` | 0ddb7dc2f1cb5c255c94614911cec9ead3ad232e | pass |

| PACKSET | `crates/allocx-vec/Cargo.toml`；`crates/allocx-slotmap/Cargo.toml` | packaged | x86_64-unknown-linux-gnu | `cargo package --offline --locked -p allocx-core -p allocx-vec -p allocx-slotmap` | 0ddb7dc2f1cb5c255c94614911cec9ead3ad232e | fail |

归档清单已核对无 benches。归档集验证在既有 Vec 的开发依赖 `allocx-arena` 处停止；
只选 Core 与 Vec 仍同错，联网重试同错。独立工作区消费端用源码路径单独选择叶包或门面，
分别通过 x86_64 原生运行与 thumbv6m 交叉编译；不据此宣称 registry 归档验证通过。

守卫覆盖放在单槽代次上限、实例语义、随机表模型、异长授权、真实 Buddy/Slab、
请求/访问双轴 Quota、普通拒绝与用户析构展开。同一结果并不验证全部目标、全部库组合
或未来后端；严格来源解释执行不替代 [SAFE-SLOTMAP](../safety/slotmap.md#SAFE-SLOTMAP)
的论证。配对入口与外部比较见[基准协议](../benchmarks/README.md)；无正式性能达标承诺。

## 本轮 small 对照

参照 `a02b69a`，候选生产实现 `d2b40b1`。Ryzen 9 7950X，Rust 1.100.1，CPU14，
4096 个历史槽，种子 11/27/53，分层配对 95% 区间，至少 20 ms/臂。
两套源码在同一二进制对同一轨迹运行；不能把上游 Basic 的比较当成改动前后比较。

| 轨迹 | 主线 → 本轮（ns/单位） | 候选/主线，95% 区间 |
|---|---:|---:|
| 读取迭代器总数，不读值（次） | 594.411 → 0.365 | 0.0006 [0.0006, 0.0006] |
| 已清空但仍有历史的表再次 clear（次） | 756.243 → 0.368 | 0.0005 [0.0005, 0.0005] |
| 首槽活、后面全空，单次 clear（次） | 748.964 → 2.639 | 0.0035 [0.0035, 0.0035] |
| 只有最后一槽活，单次 clear（次） | 752.243 → 752.083 | 0.9998 [0.9996, 0.9999] |
| 全活 fold 消费值（活项） | 0.281 → 0.283 | 1.0071 [1.0064, 1.0075] |
| 半活 fold 消费值（活项） | 0.562 → 0.487 | 0.8671 [0.8666, 0.8685] |
| 热槽删插（对） | 5.707 → 5.599 | 0.9810 [0.9804, 0.9813] |
| 同时借两键（次） | 2.638 → 2.696 | 1.0219 [1.0191, 1.0227] |

计数和空表清理不再遍历空洞；没有快速跳过任意空洞的索引。默认生产路径对主线的
21 项（含 Graph/Forest）、五项专测删除及两项显式长度/末槽，各自自对照稳定，
区间上界均低于 1.05。相对上游 slotmap 1.1.1 Basic，预留后普通插入仍约 4.36×、
反复热槽删插约 2.76×，不可据此宣称全面超过上游。x86-64 上表仍为 56 B，
借用游标因精确计数从 24 增为 32 B；每槽 stride 未变。

透明自定义键的点查、删、插包装在这个目标上与默认键对应同一汇编符号，但这不保证
融合后的循环始终同速：一次命中轨迹中，定制键/默认键为 1.068 [1.067, 1.068]
（1.254 / 1.174 ns/查），专门把整个查找遍历作为非内联函数后为 0.888 [0.888, 0.889]。
两项控制均稳定。两次上下文结果方向相反，不能用一方覆盖另一方；同次定制键热删插和
预留后插入约 1.000×、0.999×。

## 历史 small 对照（非本次改动的对照组）

实现快照 `0ddb7dc`；Ryzen 9 7950X、CPU14、Rust 1.100.1，3 种子各 8 对，每侧有效批次
至少 10 ms。12 格自对照稳定。候选/上游 Basic 1.1.1 的时间比：全表扫描 0.768、半表
扫描 0.866、点查 1.060、流式增长 1.210、热槽复用 2.670、均匀复用 2.364、
清空重填 3.060、已预留插入 4.674。基线首先保证永久退休和可恢复错误，
不能以两个扫描优势格抵消写入的真实代价。不是正式速度门槛，也不从结果推断其他布局或平台。

Buddy 审计同一 96 B 请求精确授权 96 B、允许余量授权 128 B、有界授权 97 B；
按完整槽分别可插入 3、4、3 项。填满第四项后的故障注入拒绝第五项，归还仍按 96 B。
